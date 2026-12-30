//! ピアノの発音部。RT 規約: 発音中は確保・ロック・I/O なし (ボイスの置き場は [`Synth::new`] で 1 度だけ確保する)。
//!
//! 1 ボイス = 1 つの鍵の弦 ([`KeyStrings`])。全ボイスの駒を押す力を 2 本の駒 (低音側・高音側) へ集め、1 枚の響板
//! ([`Body`]) が左右の音にする。
//!
//! 出力は buffer の切り方に依らない: 制御の刻み ([`TICK`]) は buffer をまたいで数え、ノートはそのサンプルで効かせる
//! (live と書き出しで同じ音)。

use common::dsp::{smoothing_coeff, synth_volume_amp};
use common::piano::{self as param, PARAMS};
use common::protocol::PluginParamInfo;

use super::body::{Body, Drive};
use super::case::Case;
use super::keys::{self, HIGHEST, KeySpec, LOWEST};
use super::noise::{self, Burst};
use super::resonance::{KEYS, KeyState, Resonance};
use super::string::{BLOCK, KeyStrings, Strike};
use crate::builtin::synth::EndedNotes;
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
/// 打鍵の衝撃の音の大きさ (駒を押す大きさに対して)。
const CASE: f32 = 0.025;
/// 打鍵の衝撃が駒を揺らす長さ [秒] (弾いていない弦の共鳴を起こす。衝撃そのものの音は [`Case`])。
const KNOCK_SECS: f32 = 0.000_4;
/// 奪った鍵を消す減衰 [1/s] (約 5 ms)。
const KILL: f32 = 1_400.0;
/// 音量などの平滑化の時定数 [ミリ秒]。
const SMOOTH_MS: f32 = 5.0;
/// MIDI の鍵の数。
const MIDI_KEYS: usize = 128;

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
    strings: KeyStrings,
    /// 打鍵の衝撃が駒を押す大きさと、打ってからの長さ [frame]。
    knock: f32,
    age: u32,
    /// 弾いた強さ [m/s] (離したときの音も、強く弾いた鍵ほど大きい)。
    speed: f32,
    /// 弾いた瞬間と、離したときの雑音。
    noises: [Burst; 2],
}

impl Voice {
    fn new() -> Self {
        Self { stage: Stage::Free, note_id: 0, key: 0, seq: 0, strings: KeyStrings::new(), knock: 0.0, age: 0, speed: 0.0, noises: [Burst::NONE; 2] }
    }

    /// host から見て鳴っているノートか。
    fn is_note(&self) -> bool {
        matches!(self.stage, Stage::Held | Stage::Released)
    }
}

/// 刻みごとに目標へ寄せ、刻みの間は直線でつなぐ値 (段にすると、つまみを速く動かしたときにジリジリ鳴る)。
#[derive(Clone, Copy, Default)]
struct Glide {
    from: f32,
    to: f32,
}

impl Glide {
    /// 刻みの頭。`smooth` = 残りを詰める割合、`jump` = 途中を聞かせず `target` から始める。
    fn aim(&mut self, target: f32, smooth: f32, jump: bool) {
        let diff = target - self.to;
        self.from = if jump { target } else { self.to };
        self.to = if jump || diff.abs() < 1e-5 { target } else { self.to + diff * smooth };
    }

    /// 刻みの `at` サンプル目から先の値。
    fn ramp(&self, at: usize) -> [f32; BLOCK] {
        std::array::from_fn(|i| self.from + (self.to - self.from) * ((at + i + 1) as f32 / TICK as f32))
    }

    fn is_zero(&self) -> bool {
        self.from == 0.0 && self.to == 0.0
    }
}

/// 全部のノートに効く変調か。ノート宛 (`note_id >= 0`) は使わない: 表が `MODULATABLE_PER_NOTE_ID` を立てていないので、
/// 同じ変調が全体宛にも届く。
fn is_global_mod(ev: &TimedParamEvent) -> bool {
    ev.kind == ParamEventKind::Mod && ev.note_id < 0
}

/// 鍵の表の添字。
fn index(key: u8) -> usize {
    usize::from(key).min(MIDI_KEYS - 1)
}

/// 128 鍵の表のうち、ピアノにある鍵。
fn piano_keys(keys: &[KeySpec]) -> &[KeySpec] {
    &keys[usize::from(LOWEST)..=usize::from(HIGHEST)]
}

pub struct Synth {
    sample_rate: f32,
    /// 添字 = MIDI の鍵。
    keys: Vec<KeySpec>,
    table: &'static [PluginParamInfo],
    base: [f32; PARAMS],
    mods: [f32; PARAMS],
    smooth: f32,
    volume: Glide,
    body_mix: Glide,
    width: Glide,
    resonance_mix: Glide,
    voices: Vec<Voice>,
    next_seq: u64,
    resonance: Resonance,
    body: Body,
    case: Case,
    /// 何か (弦・雑音・衝撃・響板・共鳴) がまだ鳴っている。
    rings: bool,
    /// 刻みの残り [frame]。
    tick_left: usize,
    ended: EndedNotes,
}

impl Synth {
    pub fn new() -> Self {
        let table = param::param_table();
        let keys: Vec<KeySpec> = (0..MIDI_KEYS as u8).map(keys::spec).collect();
        let mut s = Self {
            sample_rate: 48_000.0,
            resonance: Resonance::new(piano_keys(&keys), 48_000.0),
            keys,
            table,
            base: std::array::from_fn(|i| table[i].default_value as f32),
            mods: [0.0; PARAMS],
            smooth: 1.0,
            volume: Glide::default(),
            body_mix: Glide::default(),
            width: Glide::default(),
            resonance_mix: Glide::default(),
            voices: (0..VOICES).map(|_| Voice::new()).collect(),
            next_seq: 0,
            body: Body::new(48_000.0),
            case: Case::new(48_000.0),
            rings: false,
            tick_left: 0,
            ended: EndedNotes::new(),
        };
        s.set_sample_rate(48_000.0);
        s
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate.max(1.0);
        self.smooth = 1.0 - smoothing_coeff(SMOOTH_MS, self.sample_rate / TICK as f32);
        self.body = Body::new(self.sample_rate);
        self.case = Case::new(self.sample_rate);
        self.resonance = Resonance::new(piano_keys(&self.keys), self.sample_rate);
        self.reset();
    }

    /// 鳴っている音を全部捨てる (値は残す)。
    pub fn reset(&mut self) {
        self.voices.iter_mut().for_each(|v| *v = Voice::new());
        self.body.silence();
        self.case.silence();
        self.resonance.silence();
        self.rings = false;
        self.tick_left = 0;
        self.ended.clear();
    }

    /// 直前の [`Self::process`] で鳴り終わったノート。
    pub fn ended(&self) -> &EndedNotes {
        &self.ended
    }

    #[cfg(test)]
    pub fn sounding(&self) -> usize {
        self.voices.iter().filter(|v| v.stage != Stage::Free).count()
    }

    /// `left` / `right` を描く。`notes` / `params` は時刻順。
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32], notes: &[TimedNoteEvent], params: &[TimedParamEvent]) {
        self.ended.clear();
        self.drop_stale_mods(params);
        let n = left.len();
        // buffer の外の時刻は末尾のサンプルに丸める (取りこぼすと音が鳴りっぱなしになる)。
        let at = |ev: &TimedNoteEvent| (ev.time as usize).min(n.saturating_sub(1));
        let (mut pos, mut next_note, mut next_param) = (0, 0, 0);
        while pos < n {
            let was_idle = self.is_idle();
            // ノートより先に取り込む (打鍵も離鍵も、その時刻の値を読む)。
            while let Some(ev) = params.get(next_param).filter(|e| e.time as usize <= pos) {
                next_param += 1;
                self.apply_param(ev);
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
        // 最後に止まった所より後の残り。次の buffer の頭の値より前のものなので、ここで取り込んで失わない。
        for ev in &params[next_param..] {
            self.apply_param(ev);
        }
    }

    /// 出す音が何も無いか。刻みの境目でだけ成り立つ (buffer の切り方で変わらない)。
    fn is_idle(&self) -> bool {
        self.tick_left == 0 && !self.rings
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
        let spec = self.keys[index(key)];
        let dynamics = self.value(param::DYNAMICS) * 0.02;
        let strike = Strike {
            // 弱く 0.5 m/s 〜 強く 5 m/s。中心の強さ (0.75) は Dynamics で動かない。
            speed: 2.8 * 10f32.powf((velocity.clamp(0.0, 1.0) - 0.75) * dynamics),
            hardness: self.around(param::HARDNESS, 4.0),
            damping: self.damping(),
            unison: self.value(param::UNISON),
            tune: self.tuning(),
        };
        self.resonance.tune(piano_keys(&self.keys), strike.tune, strike.damping);
        let noisy = self.noise_gain();
        let seed = note_id.wrapping_mul(256) + u32::from(key);
        self.case.strike(key, CASE * spec.knock * strike.speed * noisy, strike.speed, seed);
        let v = &mut self.voices[slot];
        (v.stage, v.note_id, v.key, v.seq) = (Stage::Held, note_id, key, self.next_seq);
        (v.knock, v.age, v.speed) = (spec.knock * strike.speed * noisy, 0, strike.speed);
        v.noises[0] = Burst::start(&noise::strike(key), spec.noise * strike.speed * noisy, seed, self.sample_rate);
        v.strings.strike(key, &spec, &strike, self.sample_rate);
        self.next_seq += 1;
        self.rings = true;
    }

    /// 空いたボイス。同時発音数を越えるなら、離したものの中で最も古いもの、無ければ最も古いものを奪う。
    fn free_voice(&mut self, pos: usize) -> usize {
        if self.voices.iter().filter(|v| v.is_note()).count() >= POLYPHONY
            && let Some(i) = self.oldest(|v| v.is_note())
        {
            self.push_end(i, pos);
            self.voices[i].stage = Stage::Dying;
            self.voices[i].strings.damp(KILL);
            for b in &mut self.voices[i].noises {
                b.cut(KILL, self.sample_rate);
            }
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
        let length = self.around(param::RELEASE, 3.0);
        let damper = self.keys[index(key)].damper;
        // ダンパーの無い鍵は、鍵の戻る音だけ。
        let size = self.noise_gain() * if damper > 0.0 { 1.0 } else { 0.5 };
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
        self.ended.push(pos, note_id, key);
    }

    // ---- パラメーター --------------------------------------------------------

    /// engine は変調中の param を毎 buffer 送ってくる。来なくなった param は変調が外れたので 0 に戻す。
    fn drop_stale_mods(&mut self, params: &[TimedParamEvent]) {
        for (id, m) in self.mods.iter_mut().enumerate() {
            if *m != 0.0 && !params.iter().any(|e| is_global_mod(e) && e.param_id as usize == id) {
                *m = 0.0;
            }
        }
    }

    fn apply_param(&mut self, ev: &TimedParamEvent) {
        let to = match ev.kind {
            ParamEventKind::Value => &mut self.base,
            ParamEventKind::Mod if is_global_mod(ev) => &mut self.mods,
            ParamEventKind::Mod => return,
        };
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
        let targets = [
            LEVEL * synth_volume_amp(self.value(param::VOLUME)),
            self.value(param::BODY) * 0.01,
            self.value(param::WIDTH) * 0.02,
            (self.value(param::RESONANCE) * 0.02).powf(1.3),
        ];
        for (g, target) in [&mut self.volume, &mut self.body_mix, &mut self.width, &mut self.resonance_mix].into_iter().zip(targets) {
            g.aim(target, self.smooth, settled);
        }
        if self.resonance_mix.is_zero() {
            self.resonance.silence();
        }
        self.body.tidy();
        self.case.tidy();
        self.resonance.tidy();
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
        if !sounding && self.case.is_silent() && self.body.is_silent() && self.resonance.is_silent() {
            self.body.silence();
            self.resonance.silence();
            self.rings = false;
        }
    }

    /// 刻みの残りの中で `left.len()` サンプルを描く。
    fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        let at = TICK - self.tick_left;
        let knock_len = KNOCK_SECS * self.sample_rate;
        let mut drive = Drive::SILENT;
        let mut forces = [[0.0; BLOCK]; VOICES];
        let mut total = [0.0; BLOCK];
        for (v, force) in self.voices.iter_mut().zip(&mut forces).filter(|(v, _)| v.stage != Stage::Free) {
            v.strings.render(&mut force[..n]);
            let [to_bass, to_treble] = self.keys[index(v.key)].to;
            for (i, f) in force[..n].iter().enumerate() {
                total[i] += f;
                drive.bass[i] += f * to_bass;
                drive.treble[i] += f * to_treble;
            }
            for b in &mut v.noises {
                b.render(&mut drive.knock[..n]);
            }
            for t in &mut total[..n] {
                if v.age as f32 >= knock_len {
                    break;
                }
                *t += v.knock / OUTPUT * (std::f32::consts::PI * v.age as f32 / knock_len).sin().powi(2);
                v.age += 1;
            }
        }
        if !self.resonance_mix.is_zero() {
            for (t, k) in total.iter_mut().zip(&drive.knock) {
                *t += k / OUTPUT;
            }
            let mut keys = [KeyState::default(); KEYS];
            for (v, force) in self.voices.iter().zip(&forces).filter(|(v, _)| v.is_note()) {
                if let Some(key) = v.key.checked_sub(LOWEST).and_then(|i| keys.get_mut(usize::from(i))) {
                    *key = KeyState { own: Some(force), held: v.stage == Stage::Held };
                }
            }
            self.resonance.render(&total[..n], &keys, &self.resonance_mix.ramp(at), &mut drive.bass, &mut drive.treble);
        }
        for x in drive.bass.iter_mut().chain(&mut drive.treble) {
            *x *= OUTPUT;
        }
        self.body.render(&drive, &self.body_mix.ramp(at), left, right);
        self.case.render(left, right);
        let (volume, width) = (self.volume.ramp(at), self.width.ramp(at));
        for (i, (l, r)) in left.iter_mut().zip(right).enumerate() {
            let mid = 0.5 * (*l + *r) * volume[i];
            let side = 0.5 * (*l - *r) * volume[i] * width[i];
            (*l, *r) = (mid + side, mid - side);
        }
    }
}
