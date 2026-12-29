//! ノート起点のソース (起点 Note の LFO / Random / MSEG / Steps と ADSR) のつまみ。レーンと変調は、最新ノートの値 (値面) にも、
//! 鳴っているノートごとの値 ([`super::push_per_note_param_mods`]) にも、つまみを動かしたのと同じに効く。

use std::collections::HashMap;
use std::sync::Arc;

use common::mod_graph::{MOD_TICK_FRAMES, NoteAnchor};
use common::model::{
    AdsrConfig, AutomationLane, AutomationTarget, LaunchQuantize, LfoConfig, LfoShape, ModParam, ModRate, ModRateMode, ModRouting,
    ModSource, ModSourceKind, MsegConfig, Polarity, RandomConfig, RetriggerMode, Song, StepsConfig, Track,
};
use common::modulators::{ModTime, generator_scalar};
use common::process_data::ProcessData;
use common::song_index::SongIndex;

use crate::graph::voices::VoiceTable;
use crate::launcher::{LauncherRuntime, TrackRows, runtime::BufferSpan};
use crate::mod_plan_publish::ModPlanDelivery;
use crate::mod_tick::{ModTickRunner, TickInputs};

const SR: u32 = 48_000;
const TRACK: u32 = 7;
const DEVICE: u64 = 40;
const SOURCE: u32 = 9;
/// 押したままのノートと、離したノート (note id, 押した秒, 離した秒)。値面の「最新ノート」は後者。
const HELD: (u32, f64, Option<f64>) = (100, 0.0, None);
const LET_GO: (u32, f64, Option<f64>) = (101, 0.02, Some(0.1));
/// 値面の値を [`play`] の表に入れる番号。
const PLANE: u32 = 0;

fn song(kind: ModSourceKind) -> Song {
    let source = |id, kind| ModSource { id, owner_track_id: TRACK, color: [0.0; 3], kind, enabled: true };
    // 変調元: 測る間ずっと 1.0 を出す。
    let high = LfoConfig {
        shape: LfoShape::Square,
        rate: ModRate { mode: ModRateMode::Free, hz: 0.001, ..ModRate::default() },
        ..LfoConfig::default()
    };
    let routings = vec![ModRouting {
        id: 1,
        target: AutomationTarget::PluginParam { device_id: DEVICE, param_id: 5, legacy_device_index: None },
        source_id: SOURCE,
        depth: 1.0,
        polarity: Polarity::Unipolar,
        enabled: true,
    }];
    let track = Track { id: TRACK, mod_routings: routings, ..Default::default() };
    Song { tracks: vec![track], mod_sources: vec![source(SOURCE, kind), source(10, ModSourceKind::Lfo(high))], ..Song::default() }
}

fn knob(param: ModParam) -> AutomationTarget {
    AutomationTarget::ModSourceParam { source_id: SOURCE, param }
}

fn with_lane(mut song: Song, param: ModParam, value: f64) -> Song {
    song.push_lane(TRACK, AutomationLane::new(knob(param), value));
    song
}

fn with_modulation(mut song: Song, param: ModParam, depth: f32) -> Song {
    let target = knob(param);
    song.tracks[0].mod_routings.push(ModRouting { id: 2, target, source_id: 10, depth, polarity: Polarity::Unipolar, enabled: true });
    song
}

fn hz(hz: f32) -> ModRate {
    ModRate { mode: ModRateMode::Free, hz, ..ModRate::default() }
}

/// ノート起点になれる全種類と、そのつまみ (param, レーンで描く値)。
fn kinds() -> Vec<(ModSourceKind, Vec<(ModParam, f64)>)> {
    use ModParam as P;
    let (rate, retrigger) = (hz(5.1), RetriggerMode::Note);
    let lfo = |shape| LfoConfig { shape, rate, retrigger, ..LfoConfig::default() };
    let shaped = [(P::Rate, 7.3), (P::LfoPhase, 0.3), (P::LfoShapeAmt, 0.8), (P::LfoJitter, 0.7), (P::LfoSmooth, 0.6)];
    vec![
        (ModSourceKind::Lfo(lfo(LfoShape::SawUp)), shaped.to_vec()),
        (ModSourceKind::Lfo(lfo(LfoShape::Pulse { width: 0.4 })), vec![(P::LfoPulseWidth, 0.8)]),
        (
            ModSourceKind::Random(RandomConfig { rate, retrigger, smooth: 0.2, ..RandomConfig::default() }),
            vec![(P::Rate, 7.3), (P::RandomSmooth, 0.9)],
        ),
        (ModSourceKind::Mseg(MsegConfig { rate, retrigger, ..MsegConfig::default() }), vec![(P::Rate, 7.3)]),
        (
            ModSourceKind::Steps(StepsConfig { rate, retrigger, slew: 0.2, ..StepsConfig::default() }),
            vec![(P::Rate, 7.3), (P::StepsSlew, 0.9)],
        ),
        (
            ModSourceKind::Adsr(AdsrConfig { attack_ms: 50.0, decay_ms: 100.0, sustain: 0.5, release_ms: 200.0 }),
            vec![(P::AdsrAttack, 90.0), (P::AdsrDecay, 30.0), (P::AdsrSustain, 0.9), (P::AdsrRelease, 40.0)],
        ),
    ]
}

/// つまみ `param` を `v` に合わせる。
fn turn(kind: &mut ModSourceKind, param: ModParam, v: f64) {
    #[allow(clippy::cast_possible_truncation)]
    let x = v as f32;
    match (param, kind) {
        (ModParam::Rate, kind) => *kind.rate_mut().expect("速さの欄") = hz(x),
        (ModParam::LfoPhase, ModSourceKind::Lfo(c)) => c.phase = x,
        (ModParam::LfoPulseWidth, ModSourceKind::Lfo(c)) => c.shape = LfoShape::Pulse { width: x },
        (ModParam::LfoShapeAmt, ModSourceKind::Lfo(c)) => c.shape_amt = x,
        (ModParam::LfoJitter, ModSourceKind::Lfo(c)) => c.jitter = x,
        (ModParam::LfoSmooth, ModSourceKind::Lfo(c)) => c.smooth = x,
        (ModParam::RandomSmooth, ModSourceKind::Random(c)) => c.smooth = x,
        (ModParam::StepsSlew, ModSourceKind::Steps(c)) => c.slew = x,
        (ModParam::AdsrAttack, ModSourceKind::Adsr(c)) => c.attack_ms = x,
        (ModParam::AdsrDecay, ModSourceKind::Adsr(c)) => c.decay_ms = x,
        (ModParam::AdsrSustain, ModSourceKind::Adsr(c)) => c.sustain = x,
        (ModParam::AdsrRelease, ModSourceKind::Adsr(c)) => c.release_ms = x,
        (param, kind) => panic!("{param:?} は {} に無い", kind.short_label()),
    }
}

/// 1 刻みの、ノート 1 つの値。
struct Point {
    sample: u32,
    /// note id ([`PLANE`] = 値面)。
    note: u32,
    value: f64,
    time: ModTime,
    /// この刻みで送られた値か (ノートごとの値は、1e-6 以下しか変わらない刻みを送らない)。
    sent: bool,
}

/// `song` を `start` サンプル目から `chunks` の buffer で回し、刻みの頭ごとの値を集める。
fn play(song: &Song, start: u32, chunks: &[u32]) -> Vec<Point> {
    let index = SongIndex::build(song);
    let secs = |beat: f64| beat * 60.0 / f64::from(song.bpm);
    let beats = |secs: f64| secs * f64::from(song.bpm) / 60.0;
    let mut runner = ModTickRunner::new();
    runner.install(ModPlanDelivery::new(Arc::new(common::mod_graph::build_plan(song, 1, secs))), 0);
    runner.locate(song, &index, u64::from(start), beats(f64::from(start) / f64::from(SR)), SR);

    let mut voices = VoiceTable::new(DEVICE, true);
    for (id, on, off) in [HELD, LET_GO] {
        voices.note_on(id, 60, 0, beats(on), on, 1.0);
        if let Some(off) = off {
            voices.note_off(id, 60, off);
        }
    }
    let mut scratch = [crate::mixer::TrackScratch::new()];
    scratch[0].state.latest.anchor = Some(NoteAnchor { beat: beats(LET_GO.1), secs: LET_GO.1, release_secs: LET_GO.2 });

    let mut launcher = LauncherRuntime::for_song(song);
    let none = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut at = start;
    for &frames in chunks {
        let head = runner.mark_at(u64::from(at), SR).expect("続きの位置");
        #[allow(clippy::cast_possible_truncation)]
        let span = BufferSpan::new(head.beat, head.bpm as f32, SR, frames);
        let rows = launcher.update(song, &index, span, LaunchQuantize::Off, true);
        runner.run_buffer(song, &index, rows, u64::from(at), frames, SR, TickInputs { scratch: &scratch, ..TickInputs::default() });
        let plane = runner.plane();
        let mut pd = ProcessData::empty();
        let store = index.store(song, song.param_store_at(TRACK).expect("track"));
        super::fill_pd_param_events(
            &mut pd, song, TRACK, store, TrackRows::default(), DEVICE, SR, head.bpm, head.beat, frames, &none, plane.into(), Some(&voices), None,
        );
        for f in plane.starts(frames).filter(|f| (at + f).is_multiple_of(MOD_TICK_FRAMES)) {
            let sample = at + f;
            let tick = runner.mark_at(u64::from(sample), SR).expect("評価済みの刻み");
            let note = |(_, on, off): (u32, f64, Option<f64>), beat, now| ModTime::at_note(beat, now, beats(on), on, off);
            let value = f64::from(plane.scalar_at_frame(SOURCE, f));
            out.push(Point { sample, note: PLANE, value, time: note(LET_GO, tick.beat, tick.secs), sent: true });
            for v in [HELD, LET_GO] {
                let last = pd.param_mods_iter().filter(|m| m.note_id == v.0 as i32 && m.time <= f).last().expect("ノートごとの値");
                let ahead = f64::from(f);
                let beat = head.beat + ahead * (head.bpm / (60.0 * f64::from(SR)));
                let time = note(v, beat, f64::from(at) / f64::from(SR) + ahead / f64::from(SR));
                out.push(Point { sample, note: v.0, value: last.value, time, sent: last.time == f });
            }
        }
        at += frames;
    }
    out
}

/// 2 つの演奏の、同じ位置・同じノートの値の差の最大 (ノートごと)。
fn apart(a: &[Point], b: &[Point]) -> HashMap<u32, f64> {
    let mut worst = HashMap::new();
    // どちらもサンプル位置の順。
    for x in a {
        let from = b.partition_point(|y| y.sample < x.sample);
        let Some(y) = b[from..].iter().take_while(|y| y.sample == x.sample).find(|y| y.note == x.note) else { continue };
        let w = worst.entry(x.note).or_insert(0.0f64);
        *w = w.max((x.value - y.value).abs());
    }
    assert_eq!(worst.len(), 3, "値面と 2 つのノートを比べた");
    worst
}

/// 0.34 秒ぶん。
const CHUNKS: [u32; 16] = [1024; 16];

/// どのつまみも、レーンで描いた値・変調で動かした値が、つまみをそこへ合わせたのと同じに鳴る。
#[test]
fn ノート起点のつまみはレーンと変調でつまみを動かしたのと同じに動く() {
    let mut wrong = Vec::new();
    for (kind, params) in kinds() {
        let still = play(&song(kind.clone()), 0, &CHUNKS);
        for (param, value) in params {
            let range = common::automation::target_range(&knob(param), None);
            let depth = 0.07_f32;
            let base = common::mod_graph::param_plain(&kind, param, 120.0);
            let moved = range.from_norm(range.to_norm(base) + f64::from(depth));
            for (how, got, to) in [
                ("レーン", with_lane(song(kind.clone()), param, value), value),
                ("変調", with_modulation(song(kind.clone()), param, depth), moved),
            ] {
                let mut turned = kind.clone();
                turn(&mut turned, param, to);
                let want = play(&song(turned), 0, &CHUNKS);
                let audible = apart(&want, &still).into_values().fold(0.0, f64::max);
                assert!(audible > 0.01, "前提: {param:?} を {to} にすると値が変わる ({audible})");
                for (note, off) in apart(&play(&got, 0, &CHUNKS), &want) {
                    if off > 1e-4 {
                        wrong.push(format!("{} {param:?} {how} ノート {note}: 差 {off:.3}", kind.short_label()));
                    }
                }
            }
        }
    }
    wrong.sort();
    assert!(wrong.is_empty(), "{} 件:\n{}", wrong.len(), wrong.join("\n"));
}

/// 音符の長さで走る LFO も、速さの変調で音価から外れる (1/4 = 2 Hz から)。
#[test]
fn 音符の長さのノート起点でも速さの変調が効く() {
    let lfo = |rate| ModSourceKind::Lfo(LfoConfig { shape: LfoShape::SawUp, rate, retrigger: RetriggerMode::Note, ..LfoConfig::default() });
    let range = common::automation::target_range(&knob(ModParam::Rate), None);
    #[allow(clippy::cast_possible_truncation)]
    let moved = range.from_norm(range.to_norm(2.0) + f64::from(0.07_f32)) as f32;
    let got = play(&with_modulation(song(lfo(ModRate::default())), ModParam::Rate, 0.07), 0, &CHUNKS);
    for (note, off) in apart(&got, &play(&song(lfo(hz(moved))), 0, &CHUNKS)) {
        assert!(off < 1e-4, "ノート {note}: 差 {off}");
    }
}

/// レーンも変調も掛けていないソースの値は、設定だけの閉形式と **1 bit も違わない**。
#[test]
fn 動かしていないノート起点の値は設定のまま() {
    for (mut kind, _) in kinds() {
        for sync in [false, true] {
            if sync {
                let Some(rate) = kind.rate_mut() else { continue };
                *rate = ModRate { numerator: 1, denominator: 12, ..ModRate::default() };
            }
            for point in play(&song(kind.clone()), 0, &CHUNKS).iter().filter(|p| p.sent) {
                let want = generator_scalar(&kind, point.time).expect("generator").clamp(0.0, 1.0);
                assert_eq!(point.value, f64::from(want), "{} {} サンプル目 ノート {}", kind.short_label(), point.sample, point.note);
            }
        }
    }
}

/// つまみが動いている最中でも、値は buffer の切り方 (再生は可変、書き出しは 1024) と、鳴らし始めた位置に依らない。
#[test]
fn 動いているつまみの値は切り方と鳴らし始めに依らない() {
    for (kind, params) in kinds() {
        for (param, to) in params {
            let mut song = song(kind.clone());
            let from = common::mod_graph::param_plain(&kind, param, 120.0);
            let mut lane = AutomationLane::new(knob(param), from);
            lane.clips.push(crate::export::tests::curve_clip(&mut song, 1, 1.0, &[(0.0, from), (0.6, to)]));
            song.push_lane(TRACK, lane);
            let whole = play(&song, 0, &CHUNKS);
            for (start, chunks) in [(0, vec![480; 34]), (0, vec![333; 49]), (7_000, vec![1024; 9])] {
                for (note, off) in apart(&play(&song, start, &chunks), &whole) {
                    assert!(off < 1e-4, "{} {param:?} {start} から {} ずつ ノート {note}: 差 {off}", kind.short_label(), chunks[0]);
                }
            }
        }
    }
}

/// ノートごとの値の計算は、鳴っているノートとつまみの数に依らず、再生スレッドで確保しない。
#[cfg(feature = "rt-assert")]
#[test]
fn ノートごとの値は確保しない() {
    let mut song = song(kinds()[0].0.clone());
    let target = |param_id| AutomationTarget::PluginParam { device_id: DEVICE, param_id, legacy_device_index: None };
    song.tracks[0].mod_routings = (0..20)
        .map(|p| ModRouting { id: p + 10, target: target(p), source_id: SOURCE, depth: 1.0, polarity: Polarity::Unipolar, enabled: true })
        .collect();
    let song = with_modulation(with_lane(song, ModParam::LfoPhase, 0.3), ModParam::Rate, 0.07);
    let index = SongIndex::build(&song);
    let mut runner = ModTickRunner::new();
    runner.install(ModPlanDelivery::new(Arc::new(common::mod_graph::build_plan(&song, 1, |b| b * 0.5))), 0);
    runner.locate(&song, &index, 0, 0.0, SR);
    let mut voices = VoiceTable::new(DEVICE, true);
    for v in 0..16 {
        voices.note_on(v, 60, 0, 0.0, 0.0, 1.0);
    }
    let mut launcher = LauncherRuntime::for_song(&song);
    let none = std::collections::HashSet::new();
    let mut pd = ProcessData::empty();
    for k in 0..20_u32 {
        let at = u64::from(k * 1024);
        let head = runner.mark_at(at, SR).expect("続きの位置");
        #[allow(clippy::cast_possible_truncation)]
        let span = BufferSpan::new(head.beat, head.bpm as f32, SR, 1024);
        let rows = launcher.update(&song, &index, span, LaunchQuantize::Off, true);
        let store = index.store(&song, song.param_store_at(TRACK).expect("track"));
        pd.prepare();
        assert_no_alloc::assert_no_alloc(|| {
            runner.run_buffer(&song, &index, rows, at, 1024, SR, TickInputs::default());
            super::fill_pd_param_events(
                &mut pd, &song, TRACK, store, TrackRows::default(), DEVICE, SR, head.bpm, head.beat, 1024, &none, runner.plane().into(), Some(&voices), None,
            );
        });
    }
}
