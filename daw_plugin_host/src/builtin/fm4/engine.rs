//! FM4 の発音部。RT 規約: 確保・ロック・I/O なし (状態はすべて固定長)。
//!
//! # 速さの作り
//!
//! - ボイスは 8 本ずつの組 ([`Group`]、SoA) で、1 命令で 8 本進める。鳴っていない組は触らない。
//! - オペレーターは **1 本ずつブロック単位**で描く (変調元を先に描いてバッファで渡す)。サンプルごとに 4 段を
//!   直列にたどると、前段の sin を待つ時間がそのまま積み上がる。直列なのはフィードバックだけ。
//! - 指数・対数は、値が変わったボイスのその項目だけ (`dirty`) を [`TICK`] ごとに計算する。
//!   フィルターの折れ点だけは、エンベロープが動かすので毎刻み 8 本まとめて計算する。
//! - 2 倍で描き、全ボイスを足した 1 本にだけ半帯域フィルタを掛ける (費用がボイス数に依らない)。それでは側波が
//!   可聴域へ折り返す音 (高い鍵の深い変調) だけを、さらに倍の細かさの組 ([`Group::fine`]) で描く。
//!
//! # 出力が buffer の切り方に依らないこと
//!
//! 制御の刻み ([`TICK`]) は buffer をまたいで数え、ノートはそのサンプルで効かせる (live と書き出しで同じ音)。

use common::dsp::db_to_amp;
use common::fm4::{self, CARRIERS, ENVS, FEEDBACK_TURNS, FILTER_ENV, Fm4Param, MOD_TURNS, MODULATORS, OPS, OpParam, PARAMS};
use common::fm4_view::{Fm4View, MAX_VOICES, Sound, VoiceView};

use super::filter::{Filter, Mode};
use super::simd::{F8, LANES, Phase8, approach, sin_turns};
use crate::plugin_instance::{NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent};

/// 同時発音数。
pub const POLYPHONY: usize = MAX_VOICES;
/// 奪ったボイスを短く消す間 ([`KILL_SECS`]) の置き場を含むボイス数。
pub const VOICES: usize = GROUPS * LANES;
const GROUPS: usize = 4;
/// 制御 (エンベロープ・変調・平滑化) の刻み [frame]。
const TICK: usize = 16;
/// 1 刻みの内部サンプル数の上限 (2 倍オーバーサンプリングの、さらに倍の細かさの組)。
const BLOCK: usize = TICK * 4;
/// この sample rate 以上では、可聴域の外に折り返しの余地があるのでオーバーサンプリングしない。
const NO_OVERSAMPLING_RATE: f32 = 80_000.0;
/// 自己変調の深さ (変調指数 [rad]) がこれを越えると、普通の細かさでは 1 サンプルごとに行き来して雑音が混じる。
const FEEDBACK_NEEDS_FINE: f32 = 1.7;
/// エンベロープがこれを下回ったら無音とみなす (-80 dB)。
const SILENT: f32 = 1e-4;
/// ボイスを奪うときに消すまでの秒 (-60 dB)。
const KILL_SECS: f32 = 0.004;
/// 音量・フィードバックの平滑化の時定数 [秒]。変調の刻み (64 frame) の段差をならす。
const SMOOTH_SECS: f32 = 0.000_77;
/// アルゴリズムを替えるとき、音を絞って戻すのに掛ける刻み数 (それぞれ)。配線は鳴らしたまま替えられない。
const DUCK_TICKS: f32 = 4.0;
/// 直流を除く高域通過の折れ点 [Hz]。フィードバックの掛かった波形は中心が 0 からずれる (最大で振幅の約 4 割)。
const DC_CUTOFF_HZ: f32 = 5.0;
/// 直流の追従がこれを下回ったら無音とみなす (-100 dB)。
const DC_SILENT: f32 = 1e-5;
/// ここまでの高さに折り返しを落とさない [Hz]。
const AUDIBLE_HZ: f32 = 20_000.0;
/// 鳴り終わったあと半帯域フィルタの余韻を出し切る frame 数。
const TAIL: usize = 128;

const ALL_PARAMS: u64 = (1 << PARAMS) - 1;
const _: () = assert!(PARAMS < 64);

const fn bit(id: u32) -> u64 {
    1 << id
}
const fn op_bit(op: usize, p: OpParam) -> u64 {
    bit(fm4::op_param(op, p))
}
/// オペレーター `op` の周波数を決める param。
const fn tune_bits(op: usize) -> u64 {
    bit(fm4::PITCH) | op_bit(op, OpParam::Ratio) | op_bit(op, OpParam::Fine) | op_bit(op, OpParam::Detune)
}
/// 音量を決める param。
const fn level_bits(op: usize) -> u64 {
    bit(fm4::ALGORITHM) | op_bit(op, OpParam::Level) | op_bit(op, OpParam::Velocity)
}
/// エンベロープ `e` を決める param。
const fn env_bits(e: usize) -> u64 {
    bit(fm4::env_param(e, OpParam::Attack))
        | bit(fm4::env_param(e, OpParam::Decay))
        | bit(fm4::env_param(e, OpParam::Sustain))
        | bit(fm4::env_param(e, OpParam::Release))
}
/// 種類と傾き (替えるときは音を絞る) と、それ以外のフィルターの param。
const FILTER_MODE_BITS: u64 = bit(fm4::FILTER_TYPE) | bit(fm4::FILTER_SLOPE);
const FILTER_BITS: u64 = FILTER_MODE_BITS
    | bit(fm4::PITCH)
    | bit(fm4::FILTER_CUTOFF)
    | bit(fm4::FILTER_RESO)
    | bit(fm4::FILTER_ENV_AMOUNT)
    | bit(fm4::FILTER_KEY)
    | bit(fm4::FILTER_VELOCITY);

/// 側波の広がりを決める param。
const SPECTRUM_BITS: u64 = {
    let mut bits = bit(fm4::FEEDBACK);
    let mut op = 0;
    while op < OPS {
        bits |= tune_bits(op) | op_bit(op, OpParam::Level);
        op += 1;
    }
    bits
};

/// 8 ボイスぶんの音の状態 (`[オペレーター][レーン]`)。鳴っていないレーンは、音を出す状態 (倍率・
/// エンベロープ・積分器など) が 0。
#[derive(Clone, Copy, Default)]
struct Group {
    phase: [[u32; LANES]; OPS],
    inc: [[u32; LANES]; OPS],
    /// 出力の倍率 (エンベロープ × 音量)。刻みの間は直線で `gain_end` へ動く。
    gain: [[f32; LANES]; OPS],
    gain_inc: [[f32; LANES]; OPS],
    gain_end: [[f32; LANES]; OPS],
    /// エンベロープは刻みごとに `min(env * k + b, 1)`。
    env: [[f32; LANES]; ENVS],
    env_k: [[f32; LANES]; ENVS],
    env_b: [[f32; LANES]; ENVS],
    amp: [[f32; LANES]; OPS],
    amp_target: [[f32; LANES]; OPS],
    /// OP4 が自分の位相を動かす量。`gain` と同じく刻みの間は直線で `feedback_end` へ動く。
    feedback: [f32; LANES],
    feedback_inc: [f32; LANES],
    feedback_end: [f32; LANES],
    feedback_target: [f32; LANES],
    /// OP4 の直前のサンプル (新しい順)。
    history: [[f32; LANES]; 5],
    filter: Filter,
    /// 倍の細かさで描く組。鳴っているボイスが無いときだけ変わる。
    fine: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Free,
    /// 押している。
    Held,
    Released,
    /// 奪われて消えていく途中。ノートとしてはもう終わっている。
    Dying,
}

#[derive(Clone, Copy)]
struct Voice {
    stage: Stage,
    /// 発音した刻みの途中 (まだ [`Synth::start_fresh`] を通っていない)。
    fresh: bool,
    note_id: u32,
    key: u8,
    velocity: f32,
    seq: u64,
    /// attack 中のエンベロープ。
    attacking: u8,
    /// 離した瞬間のエンベロープ (画面が使う)。
    released_from: [f32; ENVS],
    /// 内部の Nyquist を越えたオペレーター (丸ごと折り返すので鳴らさない)。
    too_high: u8,
    /// 計算し直す項目 (bit = param id)。
    dirty: u64,
    /// このノート宛の変調。`mod_active` が値の入っている param で、そこでは全体宛の代わりにこちらを使う。
    mods: [f32; PARAMS],
    mod_active: u64,
}

const FREE_VOICE: Voice = Voice {
    stage: Stage::Free,
    fresh: false,
    note_id: 0,
    key: 0,
    velocity: 0.0,
    seq: 0,
    attacking: 0,
    released_from: [0.0; ENVS],
    too_high: 0,
    dirty: 0,
    mods: [0.0; PARAMS],
    mod_active: 0,
};

impl Voice {
    fn alive(&self) -> bool {
        self.stage != Stage::Free
    }

    /// host から見て鳴っているノートか。
    fn is_note(&self) -> bool {
        matches!(self.stage, Stage::Held | Stage::Released)
    }
}

/// 半帯域の decimator (2 経路の全域通過、係数 8)。通過域 0〜20 kHz は平坦、20 kHz 以下へ折り返す成分は
/// -98 dB 以下 (48 kHz のとき)。遅延が 2〜3 サンプルで済むので、latency を申告して全トラックを遅らせずに済む。
#[derive(Clone, Copy)]
struct Halfband {
    /// 段の境目ごとの直前の値 (0 = 入力)。2 経路はレーン 0 / 1 で同時に進める。
    z: [F8; 5],
}

impl Halfband {
    /// 段ごとの (レーン 0、レーン 1) の係数。
    const COEF: [(f32, f32); 4] = [
        (0.040_633_46, 0.150_505_13),
        (0.300_757_06, 0.460_774_5),
        (0.609_524_3, 0.738_503_8),
        (0.849_223_8, 0.949_742_8),
    ];

    fn new() -> Self {
        Self { z: [F8::splat(0.0); 5] }
    }

    /// 2 倍で描いたボイスの束 `input` を足し合わせ、半分に落として `out` に書く。
    #[inline(never)]
    fn process(&mut self, input: &[F8], out: &mut [f32]) {
        let [c0, c1, c2, c3] = Self::COEF.map(|(a, b)| F8::pair(a, b));
        let [mut z0, mut z1, mut z2, mut z3, mut z4] = self.z;
        for (o, [first, second]) in out.iter_mut().zip(input.as_chunks::<2>().0) {
            let x0 = F8::pair_of_sums(*second, *first);
            let x1 = x0.sub(z1).mul_add(c0, z0);
            let x2 = x1.sub(z2).mul_add(c1, z1);
            let x3 = x2.sub(z3).mul_add(c2, z2);
            let x4 = x3.sub(z4).mul_add(c3, z3);
            (z0, z1, z2, z3, z4) = (x0, x1, x2, x3, x4);
            *o = 0.5 * x4.sum_of_pair();
        }
        // 非正規化数は 1 演算が桁違いに遅い。
        self.z = [z0, z1, z2, z3, z4].map(|z| z.replace_where_small(z, 1e-20, F8::splat(0.0)));
    }
}

pub struct Synth {
    sample_rate: f32,
    oversample: usize,
    /// 1 刻みで目標までの残りの何割を詰めるか ([`SMOOTH_SECS`])。
    smooth: f32,
    params: Vec<Fm4Param>,
    /// オートメーション / つまみの値 (実値)。
    base: [f32; PARAMS],
    /// 直前の buffer で値が来ていた param。
    set: u64,
    global_mods: [f32; PARAMS],
    global_mod_active: u64,
    /// この buffer でノート宛の変調が来ている param。
    per_note: u64,
    algorithm: usize,
    /// 替えたい先。違う間は `duck` を 0 まで絞り、着いたら配線を替えて戻す。
    algorithm_target: usize,
    /// フィルターの種類。アルゴリズムと同じく、音を絞ってから替える。
    filter: Mode,
    filter_target: Mode,
    duck: f32,
    volume: f32,
    volume_target: f32,
    /// 出力の倍率 (`volume * duck`)。刻みの間は直線で `level_end` へ動く。
    level: f32,
    level_inc: f32,
    level_end: f32,
    groups: [Group; GROUPS],
    voices: [Voice; VOICES],
    next_seq: u64,
    tick_left: usize,
    tail: usize,
    halfband: Halfband,
    /// 細かい組の和を、ほかの組の細かさへ落とす段と、その余韻の残り [frame] (0 = 使っていない)。
    fine_halfband: Halfband,
    fine_tail: usize,
    /// 出力の直流 (引く値) と、1 サンプルでの追従の割合 ([`DC_CUTOFF_HZ`])。
    dc: f32,
    dc_follow: f32,
    /// オペレーターごとの出力 (描画の作業場所)。
    scratch: [[F8; BLOCK]; OPS],
    /// 鳴り終わったノート (`NoteEnd` として host へ返す)。
    ended: [TimedNoteEvent; common::process_data::MAX_EVENTS],
    n_ended: usize,
}

impl Synth {
    pub fn new() -> Self {
        let params = fm4::params();
        let mut s = Self {
            sample_rate: 48_000.0,
            oversample: 2,
            smooth: 0.0,
            base: std::array::from_fn(|i| params[i].default),
            params,
            set: 0,
            global_mods: [0.0; PARAMS],
            global_mod_active: 0,
            per_note: 0,
            algorithm: 0,
            algorithm_target: 0,
            filter: Mode::default(),
            filter_target: Mode::default(),
            duck: 1.0,
            volume: 0.0,
            volume_target: 0.0,
            level: 0.0,
            level_inc: 0.0,
            level_end: 0.0,
            groups: [Group::default(); GROUPS],
            voices: [FREE_VOICE; VOICES],
            next_seq: 0,
            tick_left: 0,
            tail: 0,
            halfband: Halfband::new(),
            fine_halfband: Halfband::new(),
            fine_tail: 0,
            dc: 0.0,
            dc_follow: 0.0,
            scratch: [[F8::splat(0.0); BLOCK]; OPS],
            ended: [TimedNoteEvent { time: 0, event: NoteTransition::End { note_id: 0, key: 0 } };
                common::process_data::MAX_EVENTS],
            n_ended: 0,
        };
        s.update_globals(ALL_PARAMS);
        s.set_sample_rate(48_000.0);
        s
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate.max(1.0);
        self.oversample = if self.sample_rate >= NO_OVERSAMPLING_RATE { 1 } else { 2 };
        self.smooth = 1.0 - (-(TICK as f32) / (SMOOTH_SECS * self.sample_rate)).exp();
        self.dc_follow = 1.0 - (-std::f32::consts::TAU * DC_CUTOFF_HZ / self.sample_rate).exp();
        self.reset();
    }

    /// 鳴っている音を全部捨てる (値は残す)。
    fn reset(&mut self) {
        self.groups = [Group::default(); GROUPS];
        self.voices = [FREE_VOICE; VOICES];
        self.halfband = Halfband::new();
        self.fine_halfband = Halfband::new();
        self.fine_tail = 0;
        self.dc = 0.0;
        self.tick_left = 0;
        self.tail = 0;
        self.n_ended = 0;
    }

    /// 直前の [`Self::process`] で鳴り終わったノート。
    pub fn ended(&self) -> &[TimedNoteEvent] {
        &self.ended[..self.n_ended]
    }

    /// いまの中身 (画面が出ているときだけ、buffer の終わりに呼ばれる)。
    pub fn view(&self) -> Fm4View {
        let mut view = Fm4View::default();
        for (i, v) in self.voices.iter().enumerate().filter(|(_, v)| v.is_note()) {
            let Some(slot) = view.voices.get_mut(view.n_voices) else { break };
            *slot = VoiceView {
                env: self.envelopes(i),
                released_from: v.released_from,
                attacking: v.attacking,
                released: v.stage == Stage::Released,
            };
            view.n_voices += 1;
        }
        if let Some(i) = (0..VOICES).filter(|&i| self.voices[i].is_note()).max_by_key(|&i| self.voices[i].seq) {
            view.sound = self.sound(i);
        }
        view
    }

    fn envelopes(&self, i: usize) -> [f32; ENVS] {
        self.groups[i / LANES].env.map(|lanes| lanes[i % LANES])
    }

    fn sound(&self, i: usize) -> Sound {
        let v = &self.voices[i];
        let (g, lane) = (&self.groups[i / LANES], i % LANES);
        let (cutoff, damping) = g.filter.shown(lane, g.env[FILTER_ENV][lane]);
        Sound {
            algorithm: self.algorithm,
            ratio: std::array::from_fn(|op| self.op_ratio(op, v)),
            amp: std::array::from_fn(|op| if v.too_high & (1 << op) != 0 { 0.0 } else { g.env[op][lane] * self.op_amp(op, v) }),
            feedback: self.value(fm4::FEEDBACK, Some(v)) * 0.01,
            filter: self.filter.kind,
            steep: self.filter.steep,
            cutoff,
            damping,
        }
    }

    #[cfg(test)]
    pub fn sounding(&self) -> usize {
        self.voices.iter().filter(|v| v.alive()).count()
    }

    #[cfg(test)]
    pub fn drawn_finely(&self) -> usize {
        (0..VOICES).filter(|i| self.voices[*i].alive() && self.groups[i / LANES].fine).count()
    }

    /// `out` を描く。`notes` / `params` は時刻順。
    pub fn process(&mut self, out: &mut [f32], notes: &[TimedNoteEvent], params: &[TimedParamEvent]) {
        self.n_ended = 0;
        self.restore_unset(notes.len(), params);
        self.drop_stale_mods(params);
        let n = out.len();
        // buffer の外の時刻は末尾のサンプルに丸める (取りこぼすと音が鳴りっぱなしになる)。
        let at = |ev: &TimedNoteEvent| (ev.time as usize).min(n - 1);
        let (mut pos, mut next_note, mut next_param) = (0, 0, 0);
        while pos < n {
            let was_idle = self.is_idle();
            let mut started = false;
            while let Some(ev) = notes.get(next_note).filter(|e| at(e) <= pos) {
                next_note += 1;
                match ev.event {
                    NoteTransition::On { note_id, key, velocity } => {
                        self.note_on(pos, note_id, key, velocity as f32, params);
                        started = true;
                    }
                    NoteTransition::Off { note_id, key } => self.note_off(note_id, key),
                    NoteTransition::End { .. } => {}
                }
            }
            let until = notes.get(next_note).map_or(n, at);
            if self.tick_left == 0 || started {
                while let Some(ev) = params.get(next_param).filter(|e| e.time as usize <= pos) {
                    next_param += 1;
                    self.apply_param(ev);
                }
            }
            if self.is_idle() {
                // 無音: 次のノートまで飛ぶ。
                out[pos..until].fill(0.0);
                self.halfband = Halfband::new();
                self.dc = 0.0;
                pos = until;
                continue;
            }
            if was_idle {
                self.settle();
            }
            if self.tick_left == 0 {
                self.tick(pos);
                self.tick_left = TICK;
            }
            if started {
                self.start_fresh();
            }
            let frames = self.tick_left.min(until - pos);
            self.render(&mut out[pos..pos + frames]);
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
        self.tick_left == 0 && self.tail == 0 && !self.voices.iter().any(Voice::alive)
    }

    /// 無音からの発音: 全体の値は動いていく途中を聞かせず、今の値から始める。
    fn settle(&mut self) {
        (self.algorithm, self.filter) = (self.algorithm_target, self.filter_target);
        self.duck = 1.0;
        self.volume = self.volume_target;
        self.level_end = self.volume;
    }

    // ---- ノート --------------------------------------------------------------

    fn note_on(&mut self, pos: usize, note_id: u32, key: u8, velocity: f32, params: &[TimedParamEvent]) {
        if let Some(i) = self.find_key(note_id, key) {
            // 同じノートの鳴らし直し。ノートは続いているので host には伝えない。
            self.kill(i);
        }
        if self.voices.iter().filter(|v| v.is_note()).count() >= POLYPHONY {
            // 離したものの中で最も古いもの、無ければ最も古いもの。
            let victim = (0..VOICES)
                .filter(|&i| self.voices[i].is_note())
                .min_by_key(|&i| (self.voices[i].stage == Stage::Held, self.voices[i].seq));
            if let Some(i) = victim {
                self.push_end(i, pos);
                self.kill(i);
            }
        }
        // 空きは前の組から詰める (描く組を増やさない)。空きが無いほど奪い続けたら、消えかけの最も古いもの。
        let slot = (0..VOICES).find(|&i| !self.voices[i].alive()).or_else(|| {
            (0..VOICES).filter(|&i| self.voices[i].stage == Stage::Dying).min_by_key(|&i| self.voices[i].seq)
        });
        let Some(slot) = slot else { return };
        self.groups[slot / LANES].clear(slot % LANES);
        let mut voice = Voice {
            stage: Stage::Held,
            fresh: true,
            note_id,
            key,
            velocity: velocity.clamp(0.0, 1.0),
            seq: self.next_seq,
            attacking: (1 << ENVS) - 1,
            dirty: ALL_PARAMS,
            ..FREE_VOICE
        };
        self.next_seq += 1;
        // このノート宛の変調: 発音までに届いた最後の値。まだ無ければ、次に届く値で鳴らし始める。
        for ev in params {
            let later = ev.time as usize > pos;
            if later && voice.mod_active == self.per_note {
                break;
            }
            if !valid(ev) || note_target(ev) != Some(note_id) || later && voice.mod_active & bit(ev.param_id) != 0 {
                continue;
            }
            voice.mod_active |= bit(ev.param_id);
            voice.mods[ev.param_id as usize] = ev.value as f32;
        }
        self.voices[slot] = voice;
    }

    fn note_off(&mut self, note_id: u32, key: u8) {
        if let Some(i) = self.find_key(note_id, key) {
            let released_from = self.envelopes(i);
            let v = &mut self.voices[i];
            v.stage = Stage::Released;
            v.attacking = 0;
            v.released_from = released_from;
            for e in 0..ENVS {
                v.dirty |= bit(fm4::env_param(e, OpParam::Release));
            }
        }
    }

    /// ノート 1 つ。鍵盤の試聴は複数の鍵が同じ `note_id` で届くので、鍵も見る (engine のボイス表と同じ規則)。
    fn find_key(&self, note_id: u32, key: u8) -> Option<usize> {
        self.voices.iter().position(|v| v.is_note() && v.note_id == note_id && v.key == key)
    }

    /// 変調の宛先 (試聴の id 宛の変調は engine が送らないので、id だけで決まる)。
    fn find_note(&self, note_id: u32) -> Option<usize> {
        self.voices.iter().position(|v| v.is_note() && v.note_id == note_id)
    }

    /// ボイスを短く消す。
    fn kill(&mut self, i: usize) {
        let v = &mut self.voices[i];
        (v.stage, v.attacking, v.dirty) = (Stage::Dying, 0, 0);
        let k = decay_factor(KILL_SECS, self.sample_rate);
        let (g, lane) = (&mut self.groups[i / LANES], i % LANES);
        for op in 0..OPS {
            (g.env_k[op][lane], g.env_b[op][lane]) = (k, 0.0);
        }
        // フィルターはその場で止め、鋭い山の響きだけを収める。
        (g.env_k[FILTER_ENV][lane], g.env_b[FILTER_ENV][lane]) = (1.0, 0.0);
        g.filter.target.damping[lane] = self.filter.damping(0.0);
    }

    fn push_end(&mut self, i: usize, pos: usize) {
        let Voice { note_id, key, .. } = self.voices[i];
        if let Some(slot) = self.ended.get_mut(self.n_ended) {
            *slot = TimedNoteEvent { time: pos as u32, event: NoteTransition::End { note_id, key } };
            self.n_ended += 1;
        }
    }

    // ---- パラメーター --------------------------------------------------------

    /// engine はレーンのある param の値を毎 buffer 送ってくる。来なくなった param はレーンごと消えた
    /// (最初のつまみ操作の undo 等) ので既定値へ戻す。event の枠が溢れた buffer では、来ないのが落ちたせい
    /// かもしれないので戻さない。
    fn restore_unset(&mut self, notes: usize, params: &[TimedParamEvent]) {
        let values = params.iter().filter(|e| e.kind == ParamEventKind::Value);
        let (count, seen) = values.fold((0, 0u64), |(n, seen), e| {
            (n + 1, if (e.param_id as usize) < PARAMS { seen | bit(e.param_id) } else { seen })
        });
        if notes + count >= common::process_data::MAX_EVENTS {
            self.set |= seen;
            return;
        }
        let gone = self.set & !seen;
        self.set = seen;
        for_each_bit(gone, |p| {
            let default = f64::from(self.params[p].default);
            self.apply_param(&TimedParamEvent::global(0, p as u32, default, ParamEventKind::Value));
        });
    }

    /// engine は変調中の param を毎 buffer 送ってくる。来なくなった param は変調が外れたので 0 に戻す (ノート宛が
    /// 外れたボイスは全体宛に従う)。
    fn drop_stale_mods(&mut self, params: &[TimedParamEvent]) {
        let mut global = 0u64;
        let mut per_note = 0u64;
        let mut by_voice = [0u64; VOICES];
        let mut last: Option<(u32, Option<usize>)> = None;
        for ev in params.iter().filter(|e| e.kind == ParamEventKind::Mod && valid(e)) {
            let b = bit(ev.param_id);
            let Some(note_id) = note_target(ev) else {
                global |= b;
                continue;
            };
            per_note |= b;
            let slot = match last {
                Some((id, slot)) if id == note_id => slot,
                _ => self.find_note(note_id),
            };
            last = Some((note_id, slot));
            if let Some(i) = slot {
                by_voice[i] |= b;
            }
        }
        self.per_note = per_note;
        let stale = self.global_mod_active & !global;
        for_each_bit(stale, |p| self.global_mods[p] = 0.0);
        self.global_mod_active = global;
        for (v, seen) in self.voices.iter_mut().zip(by_voice).filter(|(v, _)| v.is_note()) {
            v.dirty |= stale | v.mod_active & !seen;
            v.mod_active &= seen;
        }
        self.update_globals(stale);
    }

    fn apply_param(&mut self, ev: &TimedParamEvent) {
        if !valid(ev) {
            return;
        }
        let (p, b, value) = (ev.param_id as usize, bit(ev.param_id), ev.value as f32);
        if let Some(note_id) = note_target(ev) {
            if let Some(i) = self.find_note(note_id) {
                let v = &mut self.voices[i];
                if v.mod_active & b == 0 || v.mods[p] != value {
                    v.mod_active |= b;
                    v.mods[p] = value;
                    v.dirty |= b;
                }
            }
            return;
        }
        let is_mod = ev.kind == ParamEventKind::Mod;
        let slot = if is_mod { &mut self.global_mods[p] } else { &mut self.base[p] };
        if *slot == value {
            return;
        }
        *slot = value;
        for v in self.voices.iter_mut().filter(|v| v.is_note() && !(is_mod && v.mod_active & b != 0)) {
            v.dirty |= b;
        }
        self.update_globals(b);
    }

    /// 変調込みの実値。`voice` = ノート宛の変調を見るボイス。
    fn value(&self, id: u32, voice: Option<&Voice>) -> f32 {
        let i = id as usize;
        let own = voice.filter(|v| v.mod_active & bit(id) != 0);
        let offset = own.map_or(self.global_mods[i], |v| v.mods[i]);
        let p = &self.params[i];
        p.fit(self.base[i] + offset * (p.max - p.min))
    }

    fn update_globals(&mut self, changed: u64) {
        if changed & bit(fm4::VOLUME) != 0 {
            // 80 = -12 dB (和音で割れない既定)、100 = 0 dB。
            let v = self.value(fm4::VOLUME, None);
            self.volume_target = if v <= 0.0 { 0.0 } else { db_to_amp(-0.6 * (100.0 - v)) };
        }
        if changed & bit(fm4::ALGORITHM) != 0 {
            self.algorithm_target = self.value(fm4::ALGORITHM, None) as usize - 1;
        }
        if changed & FILTER_MODE_BITS != 0 {
            self.filter_target =
                Mode { kind: self.value(fm4::FILTER_TYPE, None) as usize, steep: self.value(fm4::FILTER_SLOPE, None) > 0.5 };
        }
    }

    /// 組の内部の sample rate [Hz]。
    fn group_rate(&self, gi: usize) -> f32 {
        self.sample_rate * self.group_steps(gi) as f32
    }

    /// 組が 1 frame に描くサンプル数。
    fn group_steps(&self, gi: usize) -> usize {
        self.oversample << usize::from(self.groups[gi].fine)
    }

    fn op_ratio(&self, op: usize, v: &Voice) -> f32 {
        let get = |p| self.value(fm4::op_param(op, p), Some(v));
        fm4::op_ratio(get(OpParam::Ratio), get(OpParam::Fine), get(OpParam::Detune))
    }

    /// オペレーターの高さ [Hz]。
    fn op_hz(&self, op: usize, v: &Voice) -> f32 {
        let semitones = f32::from(v.key) - 69.0 + self.value(fm4::PITCH, Some(v));
        440.0 * (semitones / 12.0).exp2() * self.op_ratio(op, v)
    }

    /// オペレーターの頂点の大きさ (0..=1)。
    fn op_amp(&self, op: usize, v: &Voice) -> f32 {
        let get = |p| self.value(fm4::op_param(op, p), Some(v));
        let (level, sens) = (get(OpParam::Level), get(OpParam::Velocity) * 0.01);
        fm4::level_amp(level) * (1.0 - sens * (1.0 - v.velocity))
    }

    /// 普通の細かさで描くと、側波が可聴域へ折り返すか。
    ///
    /// 側波は変調元の高さの整数倍ずつ離れて並び、内部の Nyquist を越えた分は折り返して、音程と無関係な雑音になる。
    /// 発音の時点で決める (鳴らしたまま細かさは替えられない)。
    fn needs_fine(&self, v: &Voice) -> bool {
        // 変調中の param は、後で上限まで動くものとして見積もる。
        let mut v = *v;
        for_each_bit((v.mod_active | self.global_mod_active) & SPECTRUM_BITS, |p| {
            v.mods[p] = 1.0;
            v.mod_active |= 1 << p;
        });
        let v = &v;
        let top = self.sample_rate * self.oversample as f32 - AUDIBLE_HZ;
        // 揺れる高さの上限と、その外へはみ出す側波まで含めた上限。多めに出ても、費用が増えるだけで音は悪くならない。
        let mut by = [(0.0f32, 0.0f32); OPS];
        let mut index = [0.0f32; OPS];
        for op in (0..OPS).rev() {
            let amp = self.op_amp(op, v);
            if amp == 0.0 {
                continue;
            }
            index[op] = amp * MOD_TURNS * std::f32::consts::TAU;
            let hz = self.op_hz(op, v);
            let (mut swing, mut high) = (hz, hz);
            let mut modulate = |index: f32, by_swing: f32, by_high: f32| {
                swing += index * by_swing;
                high += index * by_swing + (side_orders(index) - index).max(0.0) * by_high;
            };
            if op == OPS - 1 {
                let feedback = self.value(fm4::FEEDBACK, Some(v)) * 0.01 * FEEDBACK_TURNS * std::f32::consts::TAU;
                if feedback * amp > FEEDBACK_NEEDS_FINE {
                    return true;
                }
                modulate(feedback * amp, hz, hz);
            }
            for m in (op + 1..OPS).filter(|m| MODULATORS[self.algorithm_target][op] & (1 << m) != 0) {
                modulate(index[m], by[m].0, by[m].1);
            }
            by[op] = (swing, high);
        }
        (0..OPS).any(|op| CARRIERS[self.algorithm_target] & (1 << op) != 0 && by[op].1 > top)
    }

    /// `dirty` の項目から、ボイス `i` の係数を組み直す。
    fn refresh(&mut self, i: usize) {
        if self.voices[i].dirty == 0 {
            return;
        }
        let v = self.voices[i];
        let dirty = v.dirty;
        self.voices[i].dirty = 0;
        let (gi, lane) = (i / LANES, i % LANES);
        let carriers = CARRIERS[self.algorithm];
        let scale = |op: usize| {
            if carriers & (1 << op) != 0 { fm4::carrier_gain(self.algorithm) } else { MOD_TURNS }
        };

        if dirty & (bit(fm4::FEEDBACK) | bit(fm4::ALGORITHM)) != 0 {
            // 履歴は倍率 (`scale`) 込みの出力なので割り戻す。0.5 は 2 サンプルの平均。
            self.groups[gi].feedback_target[lane] =
                self.value(fm4::FEEDBACK, Some(&v)) * 0.01 * FEEDBACK_TURNS * 0.5 / scale(OPS - 1);
        }
        let rate = self.group_rate(gi);
        for op in 0..OPS {
            let mut relevel = dirty & level_bits(op) != 0;
            let mut too_high = v.too_high & (1 << op) != 0;
            if dirty & tune_bits(op) != 0 {
                let cycles = self.op_hz(op, &v) / rate;
                relevel |= too_high != (cycles >= 0.5);
                too_high = cycles >= 0.5;
                self.voices[i].too_high = self.voices[i].too_high & !(1 << op) | u8::from(too_high) << op;
                self.groups[gi].inc[op][lane] = (f64::from(cycles.min(0.5)) * 4_294_967_296.0) as u32;
            }
            if relevel {
                self.groups[gi].amp_target[op][lane] = if too_high { 0.0 } else { self.op_amp(op, &v) * scale(op) };
            }
        }
        for e in 0..ENVS {
            if dirty & env_bits(e) != 0 {
                self.refresh_envelope(i, e);
            }
        }
        if dirty & FILTER_BITS != 0 && self.filter.is_on() {
            self.refresh_filter(i, &v);
        }
    }

    fn refresh_filter(&mut self, i: usize, v: &Voice) {
        let get = |p| self.value(p, Some(v));
        let semitones = f32::from(v.key) - f32::from(fm4::FILTER_KEY_CENTER) + get(fm4::PITCH);
        // 半音を Cutoff の目盛へ: 100% の追従なら `100 / (12 * CUTOFF_OCTAVES)` 倍。
        let follow = semitones * get(fm4::FILTER_KEY) / (12.0 * fm4::CUTOFF_OCTAVES);
        let cutoff = get(fm4::FILTER_CUTOFF) + follow;
        let depth = get(fm4::FILTER_ENV_AMOUNT) * (1.0 - get(fm4::FILTER_VELOCITY) * 0.01 * (1.0 - v.velocity));
        let reso = if v.stage == Stage::Dying { 0.0 } else { get(fm4::FILTER_RESO) };
        let (target, lane) = (&mut self.groups[i / LANES].filter.target, i % LANES);
        (target.cutoff[lane], target.depth[lane]) = (cutoff, depth);
        target.damping[lane] = self.filter.damping(reso);
    }

    fn refresh_envelope(&mut self, i: usize, e: usize) {
        let v = &self.voices[i];
        let secs = |p| fm4::env_seconds(self.value(fm4::env_param(e, p), Some(v)));
        let (k, b) = if v.stage == Stage::Released {
            (decay_factor(secs(OpParam::Release), self.sample_rate), 0.0)
        } else if v.attacking & (1 << e) != 0 {
            (1.0, TICK as f32 / (secs(OpParam::Attack) * self.sample_rate))
        } else {
            let k = decay_factor(secs(OpParam::Decay), self.sample_rate);
            (k, self.value(fm4::env_param(e, OpParam::Sustain), Some(v)) * 0.01 * (1.0 - k))
        };
        let (g, lane) = (&mut self.groups[i / LANES], i % LANES);
        (g.env_k[e][lane], g.env_b[e][lane]) = (k, b);
    }

    // ---- 刻み ----------------------------------------------------------------

    /// 制御の 1 刻み: 鳴り終わりを片付け、係数を更新し、エンベロープを進める。
    fn tick(&mut self, pos: usize) {
        self.volume += (self.volume_target - self.volume) * self.smooth;
        if (self.volume_target - self.volume).abs() < 1e-6 {
            self.volume = self.volume_target;
        }
        let settled = |s: &Self| (s.algorithm, s.filter) == (s.algorithm_target, s.filter_target);
        let rewired = !settled(self) && self.duck <= 0.0;
        if rewired {
            (self.algorithm, self.filter) = (self.algorithm_target, self.filter_target);
            // 搬送 / 変調の役割が変わる = 全オペレーターの倍率が変わる (消えかけのボイスも)。
            for v in self.voices.iter_mut().filter(|v| v.alive()) {
                v.dirty |= bit(fm4::ALGORITHM) | FILTER_MODE_BITS;
            }
        }
        let step = if settled(self) { 1.0 } else { -1.0 } / DUCK_TICKS;
        self.duck = (self.duck + step).clamp(0.0, 1.0);
        self.level = self.level_end;
        self.level_end = self.volume * self.duck;
        self.level_inc = (self.level_end - self.level) / TICK as f32;

        let carriers = CARRIERS[self.algorithm];
        self.tail = self.tail.saturating_sub(TICK);
        if self.dc.abs() > DC_SILENT {
            // 引いている直流が 0 へ戻り切るまで続ける (途中で止めると段差になる)。
            self.tail = self.tail.max(TICK);
        }
        for i in 0..VOICES {
            let v = &self.voices[i];
            if !v.alive() || v.fresh {
                continue;
            }
            self.tail = TAIL;
            let (g, lane) = (&mut self.groups[i / LANES], i % LANES);
            let silent = (0..OPS).filter(|op| carriers & (1 << op) != 0).all(|op| {
                v.attacking & (1 << op) == 0 && g.env_b[op][lane] == 0.0 && g.env[op][lane] < SILENT
            }) && g.filter.ringing(lane) < SILENT;
            if silent {
                g.clear(lane);
                if v.is_note() {
                    self.push_end(i, pos);
                }
                self.voices[i].stage = Stage::Free;
                continue;
            }
            self.refresh(i);
            if rewired {
                self.groups[i / LANES].filter.silence(lane);
                self.snap(i);
            }
        }
        if self.fine_tail > 0 {
            self.fine_tail -= TICK;
            if (0..GROUPS).any(|gi| self.groups[gi].fine && self.group_alive(gi)) {
                self.fine_tail = TAIL;
            } else if self.fine_tail == 0 {
                self.fine_halfband = Halfband::new();
            }
        }
        for gi in 0..GROUPS {
            if self.group_alive(gi) {
                let step = 1.0 / (TICK * self.group_steps(gi)) as f32;
                let hz_per_rate = 1.0 / self.group_rate(gi);
                let g = &mut self.groups[gi];
                let peaked = g.advance(self.smooth, step);
                if self.filter.is_on() {
                    g.filter.advance(&g.env[FILTER_ENV], self.smooth, step, hz_per_rate);
                }
                self.enter_decay(gi, peaked);
            }
        }
    }

    /// attack が頂点に着いたエンベロープ (`peaked[e]` = レーンの bit) を decay に移す。
    fn enter_decay(&mut self, gi: usize, peaked: [u32; ENVS]) {
        for (e, lanes) in peaked.into_iter().enumerate() {
            for_each_bit(u64::from(lanes), |lane| {
                let i = gi * LANES + lane;
                if self.voices[i].attacking & (1 << e) != 0 {
                    self.voices[i].attacking &= !(1 << e);
                    self.refresh_envelope(i, e);
                }
            });
        }
    }

    /// このサンプルで発音したボイスの最初の刻み (刻みの途中から始まるので、残りで目標に着かせる)。
    fn start_fresh(&mut self) {
        for i in 0..VOICES {
            if !self.voices[i].fresh {
                continue;
            }
            self.voices[i].fresh = false;
            let i = self.place(i);
            let step = 1.0 / (self.tick_left * self.group_steps(i / LANES)) as f32;
            self.tail = TAIL;
            self.refresh(i);
            let (g, lane) = (&mut self.groups[i / LANES], i % LANES);
            for e in 0..ENVS {
                g.env[e][lane] = g.env_b[e][lane].min(1.0);
            }
            self.snap(i);
            let g = &mut self.groups[i / LANES];
            for op in 0..OPS {
                g.gain_inc[op][lane] = g.gain_end[op][lane] * step;
            }
        }
    }

    /// ボイス `i` の平滑化を飛ばして目標の値にする (聞こえない間に限る: 発音の瞬間と、音を絞り切ったとき)。
    fn snap(&mut self, i: usize) {
        let hz_per_rate = 1.0 / self.group_rate(i / LANES);
        let (g, lane) = (&mut self.groups[i / LANES], i % LANES);
        g.snap(lane);
        if self.filter.is_on() {
            g.filter.snap(lane, &g.env[FILTER_ENV], hz_per_rate);
        }
    }

    /// これから鳴り始めるボイス `i` を、合う細かさの組へ移す (空きが無ければそのまま)。移した先を返す。
    fn place(&mut self, i: usize) -> usize {
        let fine = self.needs_fine(&self.voices[i]);
        let free = |s: &Self, j: usize| j == i || !s.voices[j].alive();
        // まだ鳴り始めていないボイスは、自分の番に選び直す (和音の全音が先に席に着いているので、数えると動けない)。
        let empty = |s: &Self, gi: usize| (gi * LANES..(gi + 1) * LANES).all(|j| free(s, j) || s.voices[j].fresh);
        let fits = |j: &usize| free(self, *j) && (self.groups[j / LANES].fine == fine || empty(self, j / LANES));
        // 同じ細かさで鳴っている組から詰める (描く組を増やさない)。
        let Some(to) = (0..VOICES).filter(fits).min_by_key(|j| (empty(self, j / LANES), *j)) else { return i };
        if to != i {
            self.voices[to] = std::mem::replace(&mut self.voices[i], FREE_VOICE);
        }
        self.groups[to / LANES].fine = fine;
        if fine {
            self.fine_tail = TAIL;
        }
        to
    }

    fn group_alive(&self, gi: usize) -> bool {
        self.voices[gi * LANES..(gi + 1) * LANES].iter().any(Voice::alive)
    }

    // ---- 描画 ----------------------------------------------------------------

    /// 細かさが `fine` の組を `acc` に足す (`n` = 内部サンプル数)。
    fn render_groups(&mut self, fine: bool, n: usize, acc: &mut [F8]) {
        for gi in 0..GROUPS {
            if self.groups[gi].fine == fine && self.group_alive(gi) {
                let g = &mut self.groups[gi];
                if self.filter.is_on() {
                    let mut dry = [F8::splat(0.0); BLOCK];
                    g.render(self.algorithm, n, &mut self.scratch, &mut dry[..n]);
                    g.filter.render(self.filter, &dry[..n], acc);
                } else {
                    g.render(self.algorithm, n, &mut self.scratch, acc);
                }
            }
        }
    }

    fn render(&mut self, out: &mut [f32]) {
        let n = out.len() * self.oversample;
        let mut acc = [F8::splat(0.0); BLOCK / 2];
        if self.fine_tail > 0 {
            let mut fine = [F8::splat(0.0); BLOCK];
            self.render_groups(true, 2 * n, &mut fine);
            let mut sum = [0.0; BLOCK / 2];
            self.fine_halfband.process(&fine, &mut sum[..n]);
            for (a, v) in acc.iter_mut().zip(sum) {
                *a = F8::pair(v, 0.0);
            }
        }
        self.render_groups(false, n, &mut acc);
        if self.oversample == 1 {
            for (o, a) in out.iter_mut().zip(&acc) {
                *o = a.sum();
            }
        } else {
            self.halfband.process(&acc, out);
        }
        for o in out {
            self.level += self.level_inc;
            self.dc += (*o - self.dc) * self.dc_follow;
            *o = (*o - self.dc) * self.level;
        }
    }
}

impl Group {
    /// レーンを空にする。
    fn clear(&mut self, lane: usize) {
        for op in 0..OPS {
            self.phase[op][lane] = 0;
            self.inc[op][lane] = 0;
            for a in [
                &mut self.gain,
                &mut self.gain_inc,
                &mut self.gain_end,
                &mut self.amp,
                &mut self.amp_target,
            ] {
                a[op][lane] = 0.0;
            }
        }
        for a in self.env.iter_mut().chain(&mut self.env_k).chain(&mut self.env_b).chain(&mut self.history) {
            a[lane] = 0.0;
        }
        self.filter.clear(lane);
        for a in [
            &mut self.feedback,
            &mut self.feedback_inc,
            &mut self.feedback_end,
            &mut self.feedback_target,
        ] {
            a[lane] = 0.0;
        }
    }

    /// [`Synth::snap`] のオペレーターの分。
    fn snap(&mut self, lane: usize) {
        for op in 0..OPS {
            self.amp[op][lane] = self.amp_target[op][lane];
            self.gain_end[op][lane] = self.env[op][lane] * self.amp[op][lane];
        }
        self.feedback[lane] = self.feedback_target[lane];
        self.feedback_end[lane] = self.feedback_target[lane];
    }

    /// エンベロープと音量を 1 刻み進め、頂点に着いたレーンを返す。`step` = 1 / 刻みの内部サンプル数。
    fn advance(&mut self, smooth: f32, step: f32) -> [u32; ENVS] {
        let (one, zero, step, smooth) = (F8::splat(1.0), F8::splat(0.0), F8::splat(step), F8::splat(smooth));
        // 直線の始点は前の刻みの終点から取り直す (足し込みの丸め誤差を次へ持ち越さない)。
        let from = F8::load(&self.feedback_end);
        let to = approach(from, F8::load(&self.feedback_target), smooth);
        from.store(&mut self.feedback);
        to.store(&mut self.feedback_end);
        to.sub(from).mul(step).store(&mut self.feedback_inc);
        std::array::from_fn(|e| {
            let env = F8::load(&self.env[e]).mul_add(F8::load(&self.env_k[e]), F8::load(&self.env_b[e])).min(one);
            // 減衰しきった値は 0 にする (非正規化数は 1 演算が桁違いに遅い)。
            let env = env.replace_where_small(env, 1e-9, zero);
            env.store(&mut self.env[e]);
            let peaked = env.ge_mask(one);
            if e == FILTER_ENV {
                return peaked;
            }
            let op = e;
            let amp = approach(F8::load(&self.amp[op]), F8::load(&self.amp_target[op]), smooth);
            amp.store(&mut self.amp[op]);
            let from = F8::load(&self.gain_end[op]);
            from.store(&mut self.gain[op]);
            let to = env.mul(amp);
            to.store(&mut self.gain_end[op]);
            to.sub(from).mul(step).store(&mut self.gain_inc[op]);
            peaked
        })
    }

    fn render(&mut self, algorithm: usize, n: usize, scratch: &mut [[F8; BLOCK]; OPS], acc: &mut [F8]) {
        // 音の出ているオペレーター。止まっているものは描かず、変調元にも数えない。
        let mut sounding = 0u8;
        for op in (0..OPS).rev() {
            if self.is_silent(op) {
                for (p, inc) in self.phase[op].iter_mut().zip(&self.inc[op]) {
                    *p = p.wrapping_add(inc.wrapping_mul(n as u32));
                }
                if op == OPS - 1 {
                    self.history = [[0.0; LANES]; 5];
                }
                continue;
            }
            sounding |= 1 << op;
            let (head, sources) = scratch.split_at_mut(op + 1);
            let out = &mut head[op][..n];
            let mut mods = (op + 1..OPS)
                .filter(|s| MODULATORS[algorithm][op] & sounding & (1 << s) != 0)
                .map(|s| &sources[s - op - 1]);
            if op == OPS - 1 && self.feedback.iter().chain(&self.feedback_end).any(|f| *f != 0.0) {
                if self.fine {
                    self.render_feedback::<true>(op, out);
                } else {
                    self.render_feedback::<false>(op, out);
                }
            } else if let Some(first) = mods.next() {
                // 変調元は多くて 2 本 (`MODULATORS`)。
                let sum = mods.next().map(|second| add_blocks(first, second, n));
                self.render_op::<true>(op, sum.as_ref().unwrap_or(first), out);
            } else {
                self.render_op::<false>(op, &[], out);
            }
            if CARRIERS[algorithm] & (1 << op) != 0 {
                for (a, o) in acc.iter_mut().zip(out.iter()) {
                    *a = a.add(*o);
                }
            }
        }
    }

    fn is_silent(&self, op: usize) -> bool {
        self.gain[op].iter().chain(&self.gain_end[op]).all(|g| *g == 0.0)
    }

    /// 1 オペレーターを 1 ブロック描く。
    #[inline(never)]
    fn render_op<const MODULATED: bool>(&mut self, op: usize, modulation: &[F8], out: &mut [F8]) {
        let mut phase = Phase8::load(&self.phase[op]);
        let inc = Phase8::load(&self.inc[op]);
        let mut gain = F8::load(&self.gain[op]);
        let gain_inc = F8::load(&self.gain_inc[op]);
        for (i, o) in out.iter_mut().enumerate() {
            let x = phase.turns();
            let x = if MODULATED { x.add(modulation[i]) } else { x };
            gain = gain.add(gain_inc);
            *o = sin_turns(x, gain);
            phase = phase.advance(inc);
        }
        phase.store(&mut self.phase[op]);
        gain.store(&mut self.gain[op]);
    }

    /// OP4 の自己変調つき (前のサンプルに依るので直列)。普通の細かさでの直前 2 サンプルの平均を使う (DX7 と同じ、
    /// 発振を抑える)。細かい組 (`FINE`) では直前 5 サンプルを 1:2:2:2:1 で混ぜる = 遅れは同じ時間 (音色が細かさで
    /// 変わらない) で、行き来だけをよく抑える (2 つ前と 4 つ前だけでは、互い違いの 2 本の帰還に分かれて暴れる)。
    #[inline(never)]
    fn render_feedback<const FINE: bool>(&mut self, op: usize, out: &mut [F8]) {
        let mut phase = Phase8::load(&self.phase[op]);
        let inc = Phase8::load(&self.inc[op]);
        let mut gain = F8::load(&self.gain[op]);
        let gain_inc = F8::load(&self.gain_inc[op]);
        let mut amount = F8::load(&self.feedback);
        let amount_inc = F8::load(&self.feedback_inc);
        let [mut y1, mut y2, mut y3, mut y4, mut y5] = self.history.map(|h| F8::load(&h));
        let (half, quarter) = (F8::splat(0.5), F8::splat(0.25));
        for o in out.iter_mut() {
            gain = gain.add(gain_inc);
            amount = amount.add(amount_inc);
            let (near, far) = if FINE {
                (amount.mul(quarter), y2.add(y3).add(y4).mul_add(half, y5.mul(quarter)))
            } else {
                (amount, y2)
            };
            // 直前の出力 (`y1`) を最後に足す (待つのをそこだけにする)。
            let y = sin_turns(y1.mul_add(near, far.mul_add(amount, phase.turns())), gain);
            if FINE {
                (y5, y4, y3) = (y4, y3, y2);
            }
            (y2, y1) = (y1, y);
            *o = y;
            phase = phase.advance(inc);
        }
        phase.store(&mut self.phase[op]);
        gain.store(&mut self.gain[op]);
        amount.store(&mut self.feedback);
        for (y, h) in [y1, y2, y3, y4, y5].into_iter().zip(&mut self.history) {
            y.store(h);
        }
    }
}

fn add_blocks(a: &[F8; BLOCK], b: &[F8; BLOCK], n: usize) -> [F8; BLOCK] {
    let mut out = [F8::splat(0.0); BLOCK];
    for (o, (a, b)) in out[..n].iter_mut().zip(a.iter().zip(b)) {
        *o = a.add(*b);
    }
    out
}

/// 変調指数 `index` [rad] で、搬送波の 1/1000 (-60 dB) を越える側波が何本目まであるか (間は直線でつなぐ)。
fn side_orders(index: f32) -> f32 {
    /// `m` 本目のベッセル関数 J_m が 1/1000 に届く変調指数 (`m` = 0, 1, …)。
    const EDGE: [f32; 17] = [
        0.0, 0.002, 0.089, 0.364, 0.793, 1.328, 1.937, 2.598, 3.299, 4.031, 4.788, 5.565, 6.359, 7.167, 7.987, 8.818, 9.658,
    ];
    let m = EDGE.partition_point(|e| *e < index).clamp(2, EDGE.len() - 1);
    ((m - 2) as f32 + (index - EDGE[m - 1]) / (EDGE[m] - EDGE[m - 1])).max(0.0)
}

/// 知っている param への、使える値か。
fn valid(ev: &TimedParamEvent) -> bool {
    (ev.param_id as usize) < PARAMS && ev.value.is_finite()
}

/// ノート 1 つに宛てた変調なら、その id。
fn note_target(ev: &TimedParamEvent) -> Option<u32> {
    if ev.kind == ParamEventKind::Mod { u32::try_from(ev.note_id).ok() } else { None }
}

fn for_each_bit(mut bits: u64, mut f: impl FnMut(usize)) {
    while bits != 0 {
        f(bits.trailing_zeros() as usize);
        bits &= bits - 1;
    }
}

/// `secs` 秒で -60 dB になる指数減衰の、1 刻みぶんの倍率。
fn decay_factor(secs: f32, sample_rate: f32) -> f32 {
    (-(1000f32.ln()) * TICK as f32 / (secs * sample_rate)).exp()
}
