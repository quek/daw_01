//! ピアノの音の検査。

use common::meter::compute_block_peak as peak;
use common::piano as param;

use super::case::Case;
use super::engine::{POLYPHONY, Synth};
use crate::plugin_instance::{NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent};

const SR: f32 = 48_000.0;

fn on(time: u32, note_id: u32, key: u8, velocity: f64) -> TimedNoteEvent {
    TimedNoteEvent { time, event: NoteTransition::On { note_id, key, velocity } }
}

fn off(time: u32, note_id: u32, key: u8) -> TimedNoteEvent {
    TimedNoteEvent { time, event: NoteTransition::Off { note_id, key } }
}

/// `len` サンプルを `block` ごとに区切って描く (イベントの時刻は通し)。値は、engine と同じく buffer ごとにその頭で送り直す。
fn render(s: &mut Synth, len: usize, block: usize, notes: &[TimedNoteEvent], params: &[(u32, f64)]) -> [Vec<f32>; 2] {
    let params: Vec<_> = params.iter().map(|&(id, v)| TimedParamEvent::global(0, id, v, ParamEventKind::Value)).collect();
    draw_with(s, len, block, notes, |_| params.clone())
}

/// `params(その buffer の範囲)` = buffer の頭からの時刻の、値と変調。
fn draw_with(
    s: &mut Synth,
    len: usize,
    block: usize,
    notes: &[TimedNoteEvent],
    params: impl Fn(std::ops::Range<u32>) -> Vec<TimedParamEvent>,
) -> [Vec<f32>; 2] {
    let (mut l, mut r) = (vec![0.0; len], vec![0.0; len]);
    for (i, (l, r)) in l.chunks_mut(block).zip(r.chunks_mut(block)).enumerate() {
        let (from, to) = ((i * block) as u32, (i * block + l.len()) as u32);
        let inside = notes.iter().filter(|e| (from..to).contains(&e.time));
        let n: Vec<_> = inside.map(|e| TimedNoteEvent { time: e.time - from, ..*e }).collect();
        s.process(l, r, &n, &params(from..to));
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
    // 値が途中で動いても同じ (離鍵の直前に Release と音量が動く)。
    let moves = [(4_110, param::RELEASE, 100.0), (4_115, param::VOLUME, 60.0), (9_000, param::RESONANCE, 0.0), (15_000, param::RESONANCE, 80.0)];
    let moving = |block| {
        let notes = [on(0, 1, 40, 0.9), on(777, 2, 64, 0.5), off(4_120, 2, 64), on(16_000, 3, 52, 0.7)];
        draw_with(&mut Synth::new(), 30_000, block, &notes, |range| {
            let inside = moves.iter().filter(|m| range.contains(&m.0));
            inside.map(|&(t, id, v)| TimedParamEvent::global(t - range.start, id, v, ParamEventKind::Value)).collect()
        })
    };
    let whole = moving(30_000);
    for block in [64, 1024, 4_115, 4_118] {
        assert!(moving(block) == whole, "{block} frame ごとに切ると、動く値の音が変わる");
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
        ends += s.ended().as_slice().iter().filter(|e| matches!(e.event, NoteTransition::End { note_id: 7, key: 60 })).count();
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
    assert!(matches!(s.ended().as_slice(), [TimedNoteEvent { time: 2_400, event: NoteTransition::End { note_id: 1, key: 60 } }]));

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
    // Volume (bit 0) は最大で固定し、残りを端の組み合わせで。
    // 上限は、Volume・Noise (どちらも基準の +12 dB) などの倍率が最高音で全部重なった 20 倍ほどより上。
    const ALL: u32 = (1 << param::PARAMS) - 1;
    for (combo, sample_rate) in
        [(1, SR), (ALL, SR), (0x2AB, SR), (0x555, SR), (0x003, SR), (0x635, SR), (ALL, 192_000.0), (ALL, 22_050.0), (1, 22_050.0)]
    {
        let params: Vec<_> = ends(combo).collect();
        for key in [0, 21, 45, 60, 84, 108, 127] {
            // 鍵 127 (12.5 kHz) は、低い sample rate では出せない高さ。
            if key == 127 && sample_rate < SR {
                continue;
            }
            for velocity in [0.01, 1.0] {
                let x = one(sample_rate, key, velocity, 0.4, &params);
                let loudest = peak(&x);
                assert!(loudest.is_finite() && (1e-5..32.0).contains(&loudest), "鍵 {key} 強さ {velocity} {combo:b} {sample_rate} Hz: peak {loudest}");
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
        assert!((-0.3..most).contains(&change), "Resonance {resonance} で {change:+.1} dB 変わる");
    }
}

/// 全体の変調だけが効く。ノート宛の変調は同じ値が全体宛にも届くので、混ざっていても音は変わらない。
#[test]
fn modulation_meant_for_one_note_does_not_move_the_whole_piano() {
    let play = |mods: &[(i32, f64)]| {
        let params: Vec<_> = mods
            .iter()
            .map(|&(note_id, v)| TimedParamEvent { note_id, ..TimedParamEvent::global(0, param::VOLUME, v, ParamEventKind::Mod) })
            .collect();
        draw_with(&mut Synth::new(), 12_000, 512, &[on(0, 1, 60, 0.8)], |_| params.clone())
    };
    let global = play(&[(-1, 0.1)]);
    assert!(play(&[]) != global);
    assert!(play(&[(-1, 0.1), (7, -0.5)]) == global);
    assert!(play(&[(7, -0.5)]) == play(&[]));
}

/// 音量を急に動かしても、段にならずに滑らかに動く。
#[test]
fn the_volume_moves_without_steps() {
    let play = |to: f64| {
        let [l, _] = draw_with(&mut Synth::new(), 26_000, 1_000, &[on(0, 1, 60, 0.8)], |range| {
            vec![TimedParamEvent::global(0, param::VOLUME, if range.start < 24_000 { 100.0 } else { to }, ParamEventKind::Value)]
        });
        l
    };
    let (moved, still) = (play(80.0), play(100.0));
    let gains: Vec<f32> = moved[24_000..].iter().zip(&still[24_000..]).filter(|(_, s)| s.abs() > 1e-3).map(|(m, s)| m / s).collect();
    let step = gains.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    assert!(gains[gains.len() - 1] < 0.26 && step < 0.02, "1 サンプルで {step:.3} 動く");
}

/// 雑音の大きさは sample rate に依らない。
#[test]
fn the_noise_is_as_loud_at_every_sample_rate() {
    let noise = |sr: f32| {
        // 乱数のばらつきを、ノートの数でならす。
        let sum: f32 = (0..24)
            .map(|seed| {
                let mut burst = super::noise::Burst::start(&super::noise::strike(60), 1.0, seed, sr);
                let mut out = vec![0.0; (0.1 * sr) as usize];
                burst.render(&mut out);
                rms_db(&out)
            })
            .sum();
        sum / 24.0
    };
    let base = noise(48_000.0);
    for sr in [22_050.0, 96_000.0, 192_000.0] {
        assert!((noise(sr) - base).abs() < 1.5, "{sr} Hz: {:+.1} dB", noise(sr) - base);
    }
}

/// `rest()` は残響も消し、続きは新しい音源と同じ音になる。
#[test]
fn resting_drops_everything_that_still_rings() {
    use crate::plugin_instance::LoadedPlugin;
    let mut piano = super::new();
    piano.activate(f64::from(SR), 1, 512).unwrap();
    let audio = piano.audio_half();
    // SAFETY: この検査だけが触る。
    let audio = unsafe { audio.get() };
    let transport = crate::vst3_plugin_tests::stopped();
    let mut block = |notes: &[TimedNoteEvent]| {
        audio.process(512, notes, &[], &[], &[], &transport).unwrap();
        let out = audio.output_buffer(0).unwrap().to_vec();
        audio.rest();
        out
    };
    let first = block(&[on(0, 1, 60, 0.8)]);
    assert!(peak(&first) > 0.0);
    assert!(block(&[]).iter().all(|v| *v == 0.0));
    assert!(block(&[on(0, 1, 60, 0.8)]) == first);
}

/// 音を短くするほど共鳴が大きくなる、ということが無い。
#[test]
fn a_shorter_decay_does_not_raise_the_resonance() {
    let added = |decay: f64| {
        let play = |resonance: f64| one(SR, 84, 0.8, 0.3, &[(param::DECAY, decay), (param::RESONANCE, resonance)]);
        let (with, without) = (play(50.0), play(0.0));
        rms_db(&with.iter().zip(&without).map(|(a, b)| a - b).collect::<Vec<f32>>())
    };
    let (short, normal) = (added(0.0), added(50.0));
    assert!(short < normal + 1.0, "短いとき {short:.1} dB, 基準 {normal:.1} dB");
}

/// 打鍵の衝撃の波形は、同じ鍵なら打つたびに少しだけ違い、離れた鍵とは大きく違う (録音した実物の一致は、同じ鍵で 0.83〜0.99、
/// 3 つ隣で 0.48〜0.83)。どの鍵でも同じ波形だと、同じ雑音を貼り付けたように機械的に聞こえる。
#[test]
fn each_key_knocks_in_its_own_voice() {
    let knock = |key: u8, seed: u32| {
        let mut case = Case::new(SR);
        case.strike(key, 1.0, 2.0, seed);
        let mut out = vec![0.0; 4_800];
        out.chunks_mut(32).for_each(|chunk| case.render(chunk, &mut [0.0; 32][..]));
        out
    };
    let alike = |a: &[f32], b: &[f32]| {
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
        dot(a, b) / (dot(a, a) * dot(b, b)).sqrt()
    };
    let middle = |mut all: Vec<f32>| {
        all.sort_by(f32::total_cmp);
        all[all.len() / 2]
    };
    let again = middle((84..=108).map(|key| alike(&knock(key, 1), &knock(key, 2))).collect());
    let apart = middle((84..=96).map(|key| alike(&knock(key, 1), &knock(key + 12, 1))).collect());
    assert!((0.75..0.99).contains(&again), "同じ鍵 {again:.2}");
    assert!(apart < 0.5, "1 オクターブ上の鍵 {apart:.2}");
}

/// 弦の倍音のほかに 2〜3.2 kHz で鳴る物は、ごく小さい (録音した実物では、C5〜C7 の平均で全体の -27〜-44 dB)。大きいと、
/// 音符のたびにメトロノームを叩いているように聞こえる。
#[test]
fn the_knock_is_wood_and_not_a_metronome() {
    let band = |x: &[f32]| {
        let (up, down) = (common::dsp::Biquad::high_pass(SR, 2_000.0, 0.707), common::dsp::Biquad::low_pass(SR, 3_200.0, 0.707));
        let mut states = [common::dsp::BiquadState::default(); 2];
        x.iter().map(|v| { let v = states[0].process(&up, *v); states[1].process(&down, v) }).collect::<Vec<f32>>()
    };
    let shares: Vec<f32> = (72..=96).map(|key| {
        let play = |noise: f64| one(SR, key, 100.0 / 127.0, 0.12, &[(param::NOISE, noise)]);
        let (with, without) = (play(50.0), play(0.0));
        let knock: Vec<f32> = with.iter().zip(&without).map(|(a, b)| a - b).collect();
        rms_db(&band(&knock)) - rms_db(&with)
    }).collect();
    let mean = shares.iter().sum::<f32>() / shares.len() as f32;
    assert!(mean < -26.0 && shares.iter().all(|s| *s < -20.0), "平均 {mean:.1} dB: {shares:.1?}");
}
