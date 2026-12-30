//! ピアノの発音部。RT 規約: 発音中は確保・ロック・I/O なし (ボイスの置き場は [`Synth::new`] で 1 度だけ確保する)。
//!
//! 1 ボイス = 1 つの鍵の弦 ([`KeyStrings`])。全ボイスの駒を押す力を 2 本の駒 (低音側・高音側) へ集め、1 枚の響板
//! ([`Body`]) が左右の音にする。
//!
//! 出力は buffer の切り方に依らない: 制御の刻み ([`TICK`]) は buffer をまたいで数え、ノートはそのサンプルで効かせる
//! (live と書き出しで同じ音)。

use common::dsp::db_to_amp;
use common::piano::{self as param, PARAMS};
use common::protocol::PluginParamInfo;

use super::body::{Body, Drive};
use super::keys::{self, HIGHEST, KeySpec, LOWEST};
use super::noise::{self, Burst};
use super::resonance::{KEYS, KeyState, Resonance};
use super::string::{BLOCK, KeyStrings, Strike};
use crate::plugin_instance::{NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent};

/// 同時に鳴らす鍵の数。
pub const POLYPHONY: usize = 40;
/// 奪った鍵を短く消す間の置き場を含むボイス数。
const VOICES: usize = POLYPHONY + 8;
/// 制御 (値の取り込み・消えた倍音の片付け) の刻み [frame]。
const TICK: usize = BLOCK;
/// 駒を押す力 [N] → 音の大きさ。
const OUTPUT: f32 = 0.04;
/// 全体の音量。共鳴の足す分 (曲で約 1 dB) を差し引く。
const LEVEL: f32 = 0.9;
/// これより小さい駒の力は消えたものとみなす ([`OUTPUT`] を掛けて約 -100 dB)。
const SILENT_FORCE: f32 = 3e-4;
/// 打鍵の衝撃の長さ [秒]。弦の音が短く細い高音ほど目立ち、音の硬さになる。
const KNOCK_SECS: f32 = 0.000_4;
/// 離したときの雑音の大きさ (弾いた速さ 1 m/s あたり)。
const RELEASE_NOISE: f32 = 1.0;
/// 奪った鍵を消す減衰 [1/s] (約 5 ms)。
const KILL: f32 = 1_400.0;
/// 音量などの平滑化の時定数 [秒]。
const SMOOTH_SECS: f32 = 0.005;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Free,
    Held,
    Released,
    /// 奪われて消えていく途中。ノートとしてはもう終わっている。
    Dying,
}

struct Voice {
    stage: Stage,
    note_id: u32,
    key: u8,
    seq: u64,
    /// 低音側・高音側の駒への分け方 (音量の補正込み)。
    to_bass: f32,
    to_treble: f32,
    strings: KeyStrings,
    /// 打鍵の衝撃の大きさと、打ってからの長さ [frame]。
    knock: f32,
    age: u32,
    /// 弾いた強さ [m/s] (離したときの音も、強く弾いた鍵ほど大きい)。
    speed: f32,
    /// 弾いた瞬間と、離したときの雑音。
    noises: [Burst; 2],
}

impl Voice {
    fn new() -> Self {
        Self { stage: Stage::Free, note_id: 0, key: 0, seq: 0, to_bass: 0.0, to_treble: 0.0, strings: KeyStrings::new(), knock: 0.0, age: 0, speed: 0.0, noises: [Burst::default(); 2] }
    }

    /// host から見て鳴っているノートか。
    fn is_note(&self) -> bool {
        matches!(self.stage, Stage::Held | Stage::Released)
    }
}

/// 毎刻み目標へ寄せる値。
#[derive(Clone, Copy, Default)]
struct Smooth {
    now: f32,
    target: f32,
}

/// 鍵の弦の力を、低音側・高音側の駒へ分ける倍率 (音量の補正込み)。
fn to_bridges(key: u8, spec: &KeySpec) -> [f32; 2] {
    let place = f32::from(key.clamp(LOWEST, HIGHEST) - LOWEST) / f32::from(HIGHEST - LOWEST) * 0.6 + 0.2;
    [(1.0 - place).sqrt(), place.sqrt()].map(|share| share * spec.gain * OUTPUT)
}

pub struct Synth {
    sample_rate: f32,
    keys: [KeySpec; KEYS],
    table: &'static [PluginParamInfo],
    base: [f32; PARAMS],
    mods: [f32; PARAMS],
    smooth: f32,
    volume: Smooth,
    body_mix: Smooth,
    width: Smooth,
    voices: Vec<Voice>,
    next_seq: u64,
    resonance: Resonance,
    resonance_mix: Smooth,
    /// 鍵ごとの、低音側・高音側の駒への分け方。
    bridges: [[f32; 2]; KEYS],
    body: Body,
    /// 響板か共鳴する弦が、まだ鳴っている。
    body_rings: bool,
    /// 刻みの残り [frame]。
    tick_left: usize,
    /// 鳴り終わったノート (`NoteEnd` として host へ返す)。
    ended: [TimedNoteEvent; common::process_data::MAX_EVENTS],
    n_ended: usize,
}

impl Synth {
    pub fn new() -> Self {
        let table = param::param_table();
        let keys = std::array::from_fn(|i| keys::spec(LOWEST + i as u8));
        let mut s = Self {
            sample_rate: 48_000.0,
            resonance: Resonance::new(&keys, 48_000.0),
            resonance_mix: Smooth::default(),
            bridges: std::array::from_fn(|i| to_bridges(LOWEST + i as u8, &keys[i])),
            keys,
            table,
            base: std::array::from_fn(|i| table[i].default_value as f32),
            mods: [0.0; PARAMS],
            smooth: 1.0,
            volume: Smooth::default(),
            body_mix: Smooth::default(),
            width: Smooth::default(),
            voices: (0..VOICES).map(|_| Voice::new()).collect(),
            next_seq: 0,
            body: Body::new(48_000.0),
            body_rings: false,
            tick_left: 0,
            ended: [TimedNoteEvent { time: 0, event: NoteTransition::End { note_id: 0, key: 0 } }; common::process_data::MAX_EVENTS],
            n_ended: 0,
        };
        s.set_sample_rate(48_000.0);
        s
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate.max(1.0);
        self.smooth = 1.0 - (-(TICK as f32) / (SMOOTH_SECS * self.sample_rate)).exp();
        self.body = Body::new(self.sample_rate);
        self.resonance = Resonance::new(&self.keys, self.sample_rate);
        self.reset();
    }

    /// 鳴っている音を全部捨てる (値は残す)。
    pub fn reset(&mut self) {
        for v in &mut self.voices {
            v.strings.silence();
            (v.stage, v.age, v.knock, v.noises) = (Stage::Free, 0, 0.0, [Burst::default(); 2]);
        }
        self.body.silence();
        self.resonance.silence();
        self.body_rings = false;
        self.tick_left = 0;
        self.n_ended = 0;
    }

    /// 直前の [`Self::process`] で鳴り終わったノート。
    pub fn ended(&self) -> &[TimedNoteEvent] {
        &self.ended[..self.n_ended]
    }

    #[cfg(test)]
    pub fn sounding(&self) -> usize {
        self.voices.iter().filter(|v| v.stage != Stage::Free).count()
    }

    /// `left` / `right` を描く。`notes` / `params` は時刻順。
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32], notes: &[TimedNoteEvent], params: &[TimedParamEvent]) {
        self.n_ended = 0;
        self.drop_stale_mods(params);
        let n = left.len();
        // buffer の外の時刻は末尾のサンプルに丸める (取りこぼすと音が鳴りっぱなしになる)。
        let at = |ev: &TimedNoteEvent| (ev.time as usize).min(n.saturating_sub(1));
        let (mut pos, mut next_note, mut next_param) = (0, 0, 0);
        while pos < n {
            let was_idle = self.is_idle();
            let starts = notes[next_note..].iter().take_while(|e| at(e) <= pos).any(|e| matches!(e.event, NoteTransition::On { .. }));
            if self.tick_left == 0 || starts {
                while let Some(ev) = params.get(next_param).filter(|e| e.time as usize <= pos) {
                    next_param += 1;
                    self.apply_param(ev);
                }
            }
            while let Some(ev) = notes.get(next_note).filter(|e| at(e) <= pos) {
                next_note += 1;
                match ev.event {
                    NoteTransition::On { note_id, key, velocity } => self.note_on(pos, note_id, key, velocity as f32),
                    NoteTransition::Off { note_id, key } => self.note_off(note_id, key),
                    NoteTransition::End { .. } => {}
                }
            }
            let until = notes.get(next_note).map_or(n, at);
            if self.is_idle() {
                // 無音: 次のノートまで飛ぶ。
                left[pos..until].fill(0.0);
                right[pos..until].fill(0.0);
                pos = until;
                continue;
            }
            if self.tick_left == 0 {
                self.tick(pos, was_idle);
                self.tick_left = TICK;
            }
            let frames = self.tick_left.min(until - pos);
            self.render(&mut left[pos..pos + frames], &mut right[pos..pos + frames]);
            self.tick_left -= frames;
            pos += frames;
        }
        // 刻みに届かなかった残り。次の buffer の頭の値より前のものなので、ここで取り込んで失わない。
        for ev in &params[next_param..] {
            self.apply_param(ev);
        }
    }

    /// 出す音が何も無いか。刻みの境目でだけ成り立つ (buffer の切り方で変わらない)。
    fn is_idle(&self) -> bool {
        self.tick_left == 0 && !self.body_rings && self.voices.iter().all(|v| v.stage == Stage::Free)
    }

    // ---- ノート --------------------------------------------------------------

    fn note_on(&mut self, pos: usize, note_id: u32, key: u8, velocity: f32) {
        // 同じ鍵の弦はまだ揺れている: 同じ弦を、もう一度打つ。
        let same = self.voices.iter().position(|v| v.is_note() && v.key == key);
        let slot = match same {
            Some(i) => {
                if self.voices[i].note_id != note_id {
                    self.push_end(i, pos);
                }
                i
            }
            None => self.free_voice(pos),
        };
        let spec = self.spec(key);
        let dynamics = self.value(param::DYNAMICS) * 0.02;
        let strike = Strike {
            // 弱く 0.5 m/s 〜 強く 5 m/s。中心の強さ (0.75) は Dynamics で動かない。
            speed: 2.8 * 10f32.powf((velocity.clamp(0.0, 1.0) - 0.75) * dynamics),
            hardness: self.around(param::HARDNESS, 4.0),
            damping: self.damping(),
            unison: self.value(param::UNISON),
            tune: self.tuning(),
        };
        let noisy = self.noise_gain();
        let v = &mut self.voices[slot];
        [v.to_bass, v.to_treble] = to_bridges(key, &spec);
        (v.stage, v.note_id, v.key, v.seq) = (Stage::Held, note_id, key, self.next_seq);
        (v.knock, v.age, v.speed) = (spec.knock * strike.speed, 0, strike.speed);
        v.noises[0] = Burst::start(&noise::strike(key), spec.noise * strike.speed * noisy, note_id.wrapping_mul(256) + u32::from(key), self.sample_rate);
        v.strings.strike(key, &spec, &strike, self.sample_rate);
        self.next_seq += 1;
        self.body_rings = true;
    }

    fn spec(&self, key: u8) -> KeySpec {
        if (LOWEST..=HIGHEST).contains(&key) { self.keys[usize::from(key - LOWEST)] } else { keys::spec(key) }
    }

    /// 空いたボイス。同時発音数を越えるなら、離したものの中で最も古いもの、無ければ最も古いものを奪う。
    fn free_voice(&mut self, pos: usize) -> usize {
        if self.voices.iter().filter(|v| v.is_note()).count() >= POLYPHONY
            && let Some(i) = self.oldest(|v| v.is_note())
        {
            self.push_end(i, pos);
            self.voices[i].stage = Stage::Dying;
            self.voices[i].strings.damp(KILL);
        }
        let free = self.voices.iter().position(|v| v.stage == Stage::Free);
        // 空きが無いほど奪い続けたら、消えかけの最も古いもの。
        let slot = free.or_else(|| self.oldest(|v| v.stage == Stage::Dying)).unwrap_or(0);
        self.voices[slot].strings.silence();
        slot
    }

    fn oldest(&self, of: impl Fn(&Voice) -> bool) -> Option<usize> {
        let found = self.voices.iter().enumerate().filter(|(_, v)| of(v));
        found.min_by_key(|(_, v)| (v.stage == Stage::Held, v.seq)).map(|(i, _)| i)
    }

    fn note_off(&mut self, note_id: u32, key: u8) {
        let length = ((self.value(param::RELEASE) - 50.0) / 50.0 * 3.0).exp2();
        let damper = self.spec(key).damper;
        // ダンパーの無い鍵は、鍵の戻る音だけ。
        let size = RELEASE_NOISE * self.noise_gain() * if damper > 0.0 { 1.0 } else { 0.5 };
        let held = self.voices.iter_mut().find(|v| v.stage == Stage::Held && v.note_id == note_id && v.key == key);
        if let Some(v) = held {
            v.stage = Stage::Released;
            v.strings.damp(damper / length);
            v.noises[1] = Burst::start(&noise::RELEASE, size * v.speed, !(note_id.wrapping_mul(256) + u32::from(key)), self.sample_rate);
        }
    }

    /// `Noise` の倍率 (50 で 1 倍、100 で +12 dB)。
    fn noise_gain(&self) -> f32 {
        (self.value(param::NOISE) * 0.02).powi(2)
    }

    fn push_end(&mut self, i: usize, pos: usize) {
        let (note_id, key) = (self.voices[i].note_id, self.voices[i].key);
        if let Some(slot) = self.ended.get_mut(self.n_ended) {
            *slot = TimedNoteEvent { time: pos as u32, event: NoteTransition::End { note_id, key } };
            self.n_ended += 1;
        }
    }

    // ---- パラメーター --------------------------------------------------------

    /// engine は変調中の param を毎 buffer 送ってくる。来なくなった param は変調が外れたので 0 に戻す。
    fn drop_stale_mods(&mut self, params: &[TimedParamEvent]) {
        for (id, m) in self.mods.iter_mut().enumerate() {
            if *m != 0.0 && !params.iter().any(|e| e.kind == ParamEventKind::Mod && e.param_id as usize == id) {
                *m = 0.0;
            }
        }
    }

    fn apply_param(&mut self, ev: &TimedParamEvent) {
        let to = if ev.kind == ParamEventKind::Mod { &mut self.mods } else { &mut self.base };
        if let Some(slot) = to.get_mut(ev.param_id as usize).filter(|_| ev.value.is_finite()) {
            *slot = ev.value as f32;
        }
    }

    /// 50 を 1 倍として、端で `octaves` 回の 2 倍 / 半分になる倍率。
    fn around(&self, id: u32, octaves: f32) -> f32 {
        ((self.value(id) - 50.0) / 50.0 * octaves).exp2()
    }

    fn damping(&self) -> f32 {
        1.0 / self.around(param::DECAY, 2.0)
    }

    fn tuning(&self) -> f32 {
        (self.value(param::TUNE) / 1200.0).exp2()
    }

    /// 変調込みの実値。
    fn value(&self, id: u32) -> f32 {
        let i = id as usize;
        let (min, max) = (self.table[i].min_value as f32, self.table[i].max_value as f32);
        (self.base[i] + self.mods[i] * (max - min)).clamp(min, max)
    }

    // ---- 描く ----------------------------------------------------------------

    /// 刻みの頭。`settled` = 無音からの鳴り始め (全体の値は動いていく途中を聞かせず、今の値から始める)。
    fn tick(&mut self, pos: usize, settled: bool) {
        // 80 = -12 dB (和音で割れない既定)、100 = 0 dB。
        let volume = self.value(param::VOLUME);
        self.volume.target = if volume <= 0.0 { 0.0 } else { LEVEL * db_to_amp(-0.6 * (100.0 - volume)) };
        self.body_mix.target = self.value(param::BODY) * 0.01;
        self.width.target = self.value(param::WIDTH) * 0.02;
        self.resonance_mix.target = (self.value(param::RESONANCE) * 0.02).powf(1.3);
        let (tune, damping) = (self.tuning(), self.damping());
        self.resonance.tune(&self.keys, tune, damping);
        for s in [&mut self.volume, &mut self.body_mix, &mut self.width, &mut self.resonance_mix] {
            let diff = s.target - s.now;
            s.now = if settled || diff.abs() < 1e-5 { s.target } else { s.now + diff * self.smooth };
        }
        let mut sounding = false;
        for i in 0..self.voices.len() {
            if self.voices[i].stage == Stage::Free {
                continue;
            }
            let noisy = self.voices[i].noises.iter().any(|b| !b.is_over());
            if self.voices[i].strings.settle(SILENT_FORCE) > SILENT_FORCE || noisy {
                sounding = true;
                continue;
            }
            if self.voices[i].is_note() {
                self.push_end(i, pos);
            }
            self.voices[i].stage = Stage::Free;
            self.voices[i].strings.silence();
        }
        if !sounding && self.body.is_silent() && self.resonance.is_silent() {
            self.body.silence();
            self.resonance.silence();
            self.body_rings = false;
        }
    }

    fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        let knock_len = KNOCK_SECS * self.sample_rate;
        let mut drive = Drive::SILENT;
        let mut forces = [[0.0; BLOCK]; VOICES];
        let mut total = [0.0; BLOCK];
        for (v, force) in self.voices.iter_mut().zip(&mut forces).filter(|(v, _)| v.stage != Stage::Free) {
            v.strings.render(&mut force[..n]);
            for (i, f) in force[..n].iter().enumerate() {
                total[i] += f;
                drive.bass[i] += f * v.to_bass;
                drive.treble[i] += f * v.to_treble;
            }
            for b in &mut v.noises {
                b.render(&mut drive.knock[..n]);
            }
            for k in &mut drive.knock[..n] {
                if v.age as f32 >= knock_len {
                    break;
                }
                *k += v.knock * (std::f32::consts::PI * v.age as f32 / knock_len).sin().powi(2);
                v.age += 1;
            }
        }
        for (t, k) in total.iter_mut().zip(&drive.knock) {
            *t += k / OUTPUT;
        }
        let mut keys: [KeyState<'_>; KEYS] = std::array::from_fn(|i| KeyState { own: None, open: self.keys[i].damper == 0.0, to: self.bridges[i] });
        for (v, force) in self.voices.iter().zip(&forces).filter(|(v, _)| v.is_note()) {
            if let Some(key) = v.key.checked_sub(LOWEST).and_then(|i| keys.get_mut(usize::from(i))) {
                key.own = Some(force);
                key.open |= v.stage == Stage::Held;
            }
        }
        self.resonance.render(&total[..n], &keys, self.resonance_mix.now, &mut drive.bass, &mut drive.treble);
        self.body.render(&drive, self.body_mix.now, left, right);
        for (l, r) in left.iter_mut().zip(right) {
            let mid = 0.5 * (*l + *r) * self.volume.now;
            let side = 0.5 * (*l - *r) * self.volume.now * self.width.now;
            (*l, *r) = (mid + side, mid - side);
        }
    }
}
