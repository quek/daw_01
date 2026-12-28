//! Parallel (r.md #110, `docs/plan_parallel.md` §4): device ツリーを **フラットな命令列**
//! ([`ChainProgram`]) に落として RT で走らせる。
//!
//! 旧実装は device walk が 3 か所 (leaf / group bus / master) に重複していた。
//! ここが唯一の walker で、`process_track_owned` / `run_group_fx_chain` /
//! master fx はどれも [`run_chain_program`] を呼ぶ。ツリー (Parallel の中の chain の
//! 中の Parallel …) は compile 時 (off-RT、`program_build`) に展開済みなので、RT は
//! 再帰も確保もしない。
//!
//! # 信号規則
//!
//! - `Plugin`: 既存の port 直結規則 (note_in に MIDI、audio_in に audio、note_out で
//!   MIDI 置換、audio_out は audio_in ありなら置換 / 無しなら加算)。
//! - `ParallelBegin`: 現在のバス (audio L/R + MIDI) を parallel 入力に退避、sum を 0 に。
//! - `ChainBegin`: バス := parallel 入力のコピー (各 chain は同じ入力を受ける)。 r.md #112 の
//!   `Split` (帯域分割 / Mid-Side) では chain k が `ParallelBegin` で `band_split::Splitter` が
//!   作った k 番目の出力を受け、 出力数を超える chain は素通し入力のまま。
//! - `ChainEnd`: 並列 PDC の delay → post-fx snapshot → chain の gain/pan/mute →
//!   post-fader snapshot → sum に加算。MIDI は「この chain の中で note_out device が
//!   バスを置換した」ときだけ merged に寄与する。
//! - `ParallelEnd`: バス := sum。MIDI := 置換した chain があれば merged (time 順)、無ければ
//!   parallel 入力の素通し。
//! - **素材の音だけを描く Parallel** (`RenderScope::Sources`、compile が [`ParallelScratch::sources`] に焼く):
//!   chain には無音を配り (MIDI の配り方は同じ = Selector はアクティブ chain だけ)、chain の gain /
//!   pan / mute / solo・出力 trim・gain match・帯域分割 / Mid-Side を通さず、バス := 入力 (chain の
//!   最大 latency ぶん遅らせる) + chain 出力の和。入力は 1 回だけ通り、chain の中の音源はそのまま足される。
//! - `Native` (r.md #129): 内蔵 device をバスへその場で適用する (audio 置換・MIDI 素通し、
//!   `graph::native::run_native`)。bypass 中でも op は出ていて、実効の ON/OFF は block 頭で解決する。
//!
//! RT 規約: 確保・ロック・I/O なし。scratch は compile 時に Parallel / chain / 内蔵 device ごとに
//! 1 slot ずつ確保済み。

use std::ops::Range;

use common::model::{AutomationTarget, Device, LoopRegion, ParamStoreAt, Song, SplitEdge, TrackBuiltinParam};
use common::port_config::PortConfig;
use common::process_data::EventKind;
use common::song_index::{ParamStore, SongIndex};

use crate::engine::{PairLease, PluginRefs};
use crate::graph::DelayLine;
use crate::graph::band_split::Splitter;
use crate::graph::native::{NativeIo, NativeScratch};
use crate::graph::schedule::KeyIndex;
use crate::graph::voices::{VoiceTable, path_through};
use crate::launcher::TrackRows;
use crate::mixer::{MAX_EVENTS, MAX_FRAMES};
use crate::sequencer::{NoteTransition, TimedNoteEvent};
use common::mod_plane::ModTickPlaneRef;

/// 命令 1 つ。slot 番号は同じ [`ChainProgram`] の `parallels` / `chains` の index。
#[derive(Debug, Clone, PartialEq)]
pub enum ChainOp {
    /// plugin を現在のバスへ dispatch する (bypass 中の device は compile が落とす)。
    /// `own_prefx_ports`: bit k = aux 入力 port k が **自 track の Pre-FX** (この device が
    /// その点より手前なら、チェーンの頭の音) を key にする。 他 track / chain の tap は schedule の
    /// `SidechainTap` が事前に staging するが、 自 track の Pre-FX は同じ pass の snapshot を
    /// ここで直接載せる (lag 0、依存辺なし)。
    Plugin {
        device_id: u64,
        ports: PortConfig,
        own_prefx_ports: u8,
        /// r.md #117: この plugin のボイス表 (`ChainProgram::voices` の index)。
        voice_slot: u32,
    },
    /// 鳴らさない plugin (バイパス中)。届かない note-off を覚えるだけ (`VoiceTable::skip`)。
    SkipNotes { voice_slot: u32 },
    ParallelBegin { parallel_slot: u32 },
    /// `output`: この chain が受ける `Split` の出力番号 (`Split::output_of`)。 `None` = Parallel
    /// 入力そのもの。 compile 時に chain の並び順から決める。
    ChainBegin { parallel_slot: u32, chain_slot: u32, output: Option<u8> },
    ChainEnd {
        parallel_slot: u32,
        chain_slot: u32,
        /// mute / solo / gain / pan を Song snapshot から live-read するためのキー。
        parallel_id: u64,
        chain_id: u64,
        /// 並列 PDC: `(delay_lines の index, frames)`。この chain の latency が Parallel 内
        /// 最大より小さいときだけ `Some`。
        delay: Option<(u32, u32)>,
        /// chain の PostFx tap (device 通過後・gain/pan 前) を誰かが読む。
        snapshot_post_fx: bool,
        /// chain の PostFader tap (gain/pan/mute 後) を誰かが読む。
        snapshot_post_fader: bool,
    },
    /// `parallel_id`: 出力 trim / gain match を Song snapshot から live-read するためのキー。
    /// `input_delay`: 素材の音だけを描く Parallel ([`ParallelScratch::sources`]) で、入力を chain の
    /// 最大 latency に揃える `(delay_lines の index, frames)`。それ以外 / 遅延 0 は `None`。
    ParallelEnd { parallel_slot: u32, parallel_id: u64, input_delay: Option<(u32, u32)> },
    /// r.md #129: 内蔵 DSP を現在のバスへその場で適用する (audio 置換・MIDI 素通し)。
    /// bypass 中でも op は出す (実効 ON/OFF は block 頭で解決し、切り替えは crossfade)。
    /// `native_slot` = `ChainProgram::natives` の index (状態は値型の op に持てないので scratch 側)。
    Native { device_id: u64, native_slot: u32 },
    /// r.md #151: Mix (原音との混ぜ具合) を持つ device の手前。現在のバスを原音として
    /// `ChainProgram::mix_dry[depth]` に退避する。`depth` = 入れ子の深さ (Parallel の Mix の中に
    /// device の Mix が入る。区間は必ず入れ子なので、退避先は深さごとに 1 組で足りる)。
    /// 混ぜる必要が無い buffer (mix が 1 で動かず、Δ でもない) は退避もしない — ただし `has_delay`
    /// (原音を遅らせる device) は遅延線の履歴を切らさないよう毎 buffer 退避して進める。
    MixBegin { depth: u32, device_id: u64, has_delay: bool },
    /// [`ChainOp::MixBegin`] と対。バス := 原音 + (エフェクト後 − 原音) × mix。Δ (差分試聴、
    /// `NativeIo::delta`) 中は原音を引いた差分だけにする。mix が 1 で Δ でなければバスに触らない
    /// (= この段が無いのと同じ音)。
    /// `delay`: 原音を device の latency に揃える `(delay_lines の index, frames)`。遅延 0 は `None`。
    MixEnd { depth: u32, device_id: u64, delay: Option<(u32, u32)> },
    /// 主役の楽器の直後 (`common::model::after_instrument_index`、必ず top-level): 焼いた楽器の音
    /// (`ChainProgram::after_instrument`) をバスへ足す。`latency` = ここまでの device 列の latency、
    /// `delay` = それに track の input delay を足して揃える `(delay_lines の index, frames)`
    /// ([`ChainProgram::align_after_instrument`])。
    AfterInstrument { latency: u32, delay: Option<(u32, u32)> },
}

/// [`ChainOp::AfterInstrument`] の遅延線の `ChainProgram::delay_keys` (device / chain の id と衝突しない)。
const AFTER_INSTRUMENT_KEY: u64 = u64::MAX;

/// Parallel 1 つぶんの RT scratch。
pub struct ParallelScratch {
    /// 再 compile 跨ぎの状態移送のキー (= `Parallel::id`)。
    pub parallel_id: u64,
    /// Parallel 入力 (= 全 chain の共通入力、chain の PreFx tap でもある)。
    pub in_l: Vec<f32>,
    pub in_r: Vec<f32>,
    pub in_midi: Vec<TimedNoteEvent>,
    /// chain 出力の合算。
    pub sum_l: Vec<f32>,
    pub sum_r: Vec<f32>,
    /// MIDI を置換した chain の出力を集めたもの。
    pub merged_midi: Vec<TimedNoteEvent>,
    pub any_midi_replaced: bool,
    /// 入力 / 出力のノートの経路 (`voices::path_through`)。
    pub in_path: u64,
    pub out_path: u64,
    /// 出力 trim の per-sample ramp (automation + 変調)。
    pub out_gain_ramp: Vec<f32>,
    /// gain match の状態: 入力 / 出力の mean square (一次 IIR)、 現在掛けている match gain。
    pub in_ms: f32,
    pub out_ms: f32,
    pub match_gain: f32,
    /// r.md #112: 入力の分割器 (`Split::None` 以外のとき compile が置く)。 分割された chain の
    /// 入力と `PreFx` tap はここから読む。
    pub split: Option<Splitter>,
    /// 素材の音だけを描く (`RenderScope::Sources`、module doc の信号規則)。compile 時に焼く。
    pub sources: bool,
    /// この buffer でこの Parallel のどれかの chain が solo か (`ParallelBegin` が見る)。
    pub any_chain_solo: bool,
}

/// gain match の窓 (一次 IIR の時定数、秒)。 ポンピングが出ない程度に遅く。
const MATCH_TAU_SECS: f32 = 0.5;
/// gain match が動く下限の mean square (≈ -80 dBFS)。 これ未満 (無音) は直前の gain を保持。
const MATCH_SILENCE_MS: f32 = 1e-8;
/// match gain の範囲 (±12 dB)。
const MATCH_GAIN_MIN: f32 = 0.25;
const MATCH_GAIN_MAX: f32 = 4.0;

impl ParallelScratch {
    /// `n_chains` = chain 数 (`Split::Selector` が chain ごとの出力を持つ)。`sources` = 素材の音だけを描く。
    pub fn new(parallel_id: u64, split: common::model::Split, n_chains: usize, sources: bool) -> Self {
        Self {
            parallel_id,
            split: Splitter::new(split, n_chains),
            sources,
            in_l: vec![0.0; MAX_FRAMES],
            in_r: vec![0.0; MAX_FRAMES],
            in_midi: Vec::with_capacity(MAX_EVENTS),
            sum_l: vec![0.0; MAX_FRAMES],
            sum_r: vec![0.0; MAX_FRAMES],
            merged_midi: Vec::with_capacity(MAX_EVENTS),
            any_midi_replaced: false,
            in_path: 0,
            out_path: 0,
            out_gain_ramp: vec![1.0; MAX_FRAMES],
            in_ms: 0.0,
            out_ms: 0.0,
            match_gain: 1.0,
            any_chain_solo: false,
        }
    }

    /// gain match を 1 buffer ぶん進めて、 この buffer の終端で掛ける gain を返す。
    /// 入力 (`in_l/r`) と和 (`sum_l/r`、chain gain 込み) の mean square を時定数
    /// [`MATCH_TAU_SECS`] で追い、 `sqrt(in/out)` を [`MATCH_GAIN_MIN`, `MATCH_GAIN_MAX`] に
    /// 収めたもの。 無音の間は直前の値を保持。 RT 確保なし。
    fn update_gain_match(&mut self, n: usize, sample_rate: u32) -> f32 {
        if n == 0 {
            return self.match_gain;
        }
        let (mut in_acc, mut out_acc) = (0.0f32, 0.0f32);
        for i in 0..n {
            in_acc += self.in_l[i] * self.in_l[i] + self.in_r[i] * self.in_r[i];
            out_acc += self.sum_l[i] * self.sum_l[i] + self.sum_r[i] * self.sum_r[i];
        }
        let inv = 1.0 / (2 * n) as f32;
        let a = (n as f32 / (MATCH_TAU_SECS * sample_rate.max(1) as f32)).clamp(0.0, 1.0);
        self.in_ms += (in_acc * inv - self.in_ms) * a;
        self.out_ms += (out_acc * inv - self.out_ms) * a;
        if self.in_ms > MATCH_SILENCE_MS && self.out_ms > MATCH_SILENCE_MS {
            (self.in_ms / self.out_ms).sqrt().clamp(MATCH_GAIN_MIN, MATCH_GAIN_MAX)
        } else {
            self.match_gain
        }
    }
}

/// chain 1 本ぶんの RT scratch。
pub struct ChainScratch {
    pub chain_id: u64,
    /// per-sample gain / pan ramp (`fill_target_ramp` が毎 buffer 埋める)。
    pub gain_ramp: Vec<f32>,
    pub pan_ramp: Vec<f32>,
    /// `TapPoint::PostFx` (device 通過後・gain/pan 前) の snapshot。
    pub post_fx_l: Vec<f32>,
    pub post_fx_r: Vec<f32>,
    /// `TapPoint::PostFader` (gain/pan/mute 後) の snapshot。
    pub post_fader_l: Vec<f32>,
    pub post_fader_r: Vec<f32>,
}

impl ChainScratch {
    pub fn new(chain_id: u64) -> Self {
        Self {
            chain_id,
            gain_ramp: vec![1.0; MAX_FRAMES],
            pan_ramp: vec![0.0; MAX_FRAMES],
            post_fx_l: vec![0.0; MAX_FRAMES],
            post_fx_r: vec![0.0; MAX_FRAMES],
            post_fader_l: vec![0.0; MAX_FRAMES],
            post_fader_r: vec![0.0; MAX_FRAMES],
        }
    }
}

/// r.md #151: Mix の原音の退避 (入れ子の深さ 1 つぶん)。
pub struct MixScratch {
    pub dry_l: Vec<f32>,
    pub dry_r: Vec<f32>,
    /// この buffer の `MixBegin` が原音を退避したか (`MixEnd` はこれが立っているときだけ混ぜる)。
    pub active: bool,
}

impl MixScratch {
    pub fn new() -> Self {
        Self { dry_l: vec![0.0; MAX_FRAMES], dry_r: vec![0.0; MAX_FRAMES], active: false }
    }
}

impl Default for MixScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// pass 1 (`process_track_owned`) でこの track が何をするか。compile 時に配線トポロジから焼く
/// (RT で Song を歩いて判定しない — plugin を列挙する判定は確保を伴う、r.md #129 §18-B と同じ理由)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pass1Role {
    /// leaf: device チェーン全部 → PostFx 点 → フェーダー。
    #[default]
    Leaf,
    /// group / return / パラアウト先: pass 1 では何もしない (合流と device は pass 2 の `ProcessGroupFx`)。
    Bus,
    /// パラアウトの楽器兼 group: 楽器の prefix `[..pass1_end]` だけ。残りとフェーダーは pass 2。
    /// `main_to_child` = 楽器の main 出力も子トラックへ送る (全部子、`Track::paraout_main_to_child`)。
    /// pass 1 は自分の scratch を空にし、pass 2 の合流は clearing `Mix` になる (compile の emit と同じ値)。
    GroupWithInstrument { main_to_child: bool },
    /// r.md #131: いま実行しないトラック (実効的に無効か、host への読み込み中の plugin を持つ — `Song::executable_mask`)。
    /// device を持たない空の program で、直列トレースにも `nodes` にも手が
    /// 無い (= CPU を使わない)。scratch は schedule を差し込むときに 1 回だけ無音にする
    /// (`mixer::silence_disabled_rows`) — 誰も書かないので、メーター / Global Sampler が読んでも無音のまま。
    Disabled,
}

/// 1 track (または master) の device ツリーを展開した命令列 + その scratch。
/// `Schedule` が track index 順に 1 つずつ持つ (`track_programs`) + master 用 1 つ。
pub struct ChainProgram {
    /// 所有 track (`MASTER_TRACK_ID` = master)。automation / 変調の store を引くキー。
    pub track_id: u32,
    /// pass 1 の役割 (`compile_schedule` が Topology から設定する。master は使わない)。
    pub pass1_role: Pass1Role,
    pub ops: Vec<ChainOp>,
    /// パラアウト (`docs/plan_paraout.md`): pass 1 で走らせる op の終端 (exclusive)。
    /// 通常は `ops.len()`。group-with-instrument では instrument prefix の終端で、
    /// `[pass1_end..]` は pass 2 (`ProcessGroupFx`) が走らせる。
    pub pass1_end: usize,
    /// トラックの Pre-FX (`TapPoint::PreFx`) を取る点: この op の手前 (必ず top-level の device の境目)。
    /// `common::model::pre_fx_index` を役割に合わせたもの (`BuiltProgram::set_pass1_role`)。
    pub pre_fx_op: usize,
    pub parallels: Vec<ParallelScratch>,
    pub chains: Vec<ChainScratch>,
    /// 並列 PDC の delay line (`ChainOp::ChainEnd::delay` / `ChainOp::ParallelEnd::input_delay` の index)。
    pub delay_lines: Vec<DelayLine>,
    /// `delay_lines` と平行な stable key (= `ParallelChain::id`、素材の音だけを描く Parallel の入力は
    /// `Parallel::id`、r.md #151 の Mix の原音は `Device::id`。どれも同じ id 空間で、Mix の段は素材だけを
    /// 描く scope には置かないので衝突しない。再 compile 跨ぎの状態移送)。
    pub delay_keys: Vec<u64>,
    /// r.md #117: plugin ごとのボイス表 (`ChainOp::Plugin::voice_slot`)。 device id で移送。
    pub voices: Vec<VoiceTable>,
    /// r.md #129: 内蔵 device の scratch (`ChainOp::Native::native_slot`)。device id で移送。
    pub natives: Vec<NativeScratch>,
    /// crossfade 中の dry 退避。op は直列なので 1 組。`natives` が空なら確保しない。
    pub native_dry_l: Vec<f32>,
    pub native_dry_r: Vec<f32>,
    /// r.md #151: Mix の原音の退避 (`ChainOp::MixBegin::depth` ごとに 1 つ)。
    pub mix_dry: Vec<MixScratch>,
    /// r.md #151: Mix の per-sample ramp (automation + 変調)。op は直列なので 1 本。`mix_dry` が空なら確保しない。
    pub mix_ramp: Vec<f32>,
    /// 主役の楽器の直後から流すクリップの音 (`RenderedEvent::after_instrument`、`MAX_FRAMES`)。pass 1 が毎 buffer
    /// 描き直し、[`ChainOp::AfterInstrument`] が読む。その op が無ければ `None`。
    pub after_instrument: Option<(Vec<f32>, Vec<f32>)>,
    /// いま MIDI バスにあるノートの経路 (`voices::path_through`)。op の列を回す前に
    /// 呼び側が決める (トラックのノートなら 0、ノートの来ない段は `voices::NO_NOTES`)。列を分けて回しても続きから。
    pub note_path: u64,
    /// この track の Pre-FX / PostFx (pre-fader) の snapshot を誰かが読むか。compile 時に焼く
    /// (RT で Song を歩いて判定しない、§18-B)。PostFx は pre-fader send も含む。
    pub snapshot_pre_fx: bool,
    pub snapshot_post_fx: bool,
    /// device 列の後にトラックのフェーダー (volume / pan / mute / solo) を掛けるか (`RenderScope::fader`、compile 時に
    /// 焼く)。`false` はフェーダーを素通しする (`process_track_owned` / `run_group_fx_chain`)。master は使わない。
    pub fader: bool,
    /// SC Listen: この buffer で検出信号を書いた Comp の slot。トラック出力 (PostFx 点) で消費する
    /// (`graph::native::apply_listen_override`)。
    pub listen_pending: Option<u32>,
    /// 再 compile 跨ぎの状態移送で、この program が「旧」になったときに引く鍵の索引 ([`Self::index_state_keys`])。
    pub state_keys: ProgramKeys,
}

/// [`ChainProgram::adopt_state_from`] の突き合わせの鍵の索引。
#[derive(Debug, Default)]
pub struct ProgramKeys {
    delay: KeyIndex<u64>,
    chains: KeyIndex<u64>,
    parallels: KeyIndex<u64>,
    voices: KeyIndex<u64>,
    natives: KeyIndex<u64>,
}

impl ChainProgram {
    pub fn empty(track_id: u32) -> Self {
        Self {
            track_id,
            pass1_role: Pass1Role::Leaf,
            ops: Vec::new(),
            pass1_end: 0,
            pre_fx_op: 0,
            parallels: Vec::new(),
            chains: Vec::new(),
            delay_lines: Vec::new(),
            delay_keys: Vec::new(),
            voices: Vec::new(),
            natives: Vec::new(),
            native_dry_l: Vec::new(),
            native_dry_r: Vec::new(),
            mix_dry: Vec::new(),
            mix_ramp: Vec::new(),
            after_instrument: None,
            note_path: 0,
            snapshot_pre_fx: false,
            snapshot_post_fx: false,
            fader: true,
            listen_pending: None,
            state_keys: ProgramKeys::default(),
        }
    }

    /// [`Self::adopt_state_from`] の鍵の索引を作る (off-thread、program を組み終えた後)。
    pub fn index_state_keys(&mut self) {
        self.state_keys = ProgramKeys {
            delay: KeyIndex::build(self.delay_keys.iter().copied()),
            chains: KeyIndex::build(self.chains.iter().map(|c| c.chain_id)),
            parallels: KeyIndex::build(self.parallels.iter().map(|r| r.parallel_id)),
            voices: KeyIndex::build(self.voices.iter().map(|v| v.device_id)),
            natives: KeyIndex::build(self.natives.iter().map(|n| n.device_id)),
        };
    }

    /// [`ChainOp::AfterInstrument`] の音を、頭からチェーンを通ってきた音に揃える (off-thread。track の input delay は
    /// program を組んだ後に決まるので、compile が最後に呼ぶ)。
    pub fn align_after_instrument(&mut self, input_delay: u32) {
        let found = self.ops.iter_mut().find_map(|op| match op {
            ChainOp::AfterInstrument { latency, delay } => Some((latency.saturating_add(input_delay), delay)),
            _ => None,
        });
        let Some((frames @ 1.., delay)) = found else { return };
        *delay = Some((self.delay_lines.len() as u32, frames));
        self.delay_lines.push(DelayLine::with_capacity(frames as usize + 1));
        self.delay_keys.push(AFTER_INSTRUMENT_KEY);
        self.state_keys.delay = KeyIndex::build(self.delay_keys.iter().copied());
    }

    /// 再 compile 跨ぎの状態移送 (`Schedule::adopt_state_from` と同じ契約、RT 上で
    /// 呼ばれる = ポインタ swap と f32 コピーのみ)。delay line は chain id で、chain の
    /// tap snapshot も chain id で引き継ぐ (同 track 内 chain sidechain は前 buffer の
    /// snapshot を読むので、捨てると編集のたびに 1 buffer 無音が入る)。
    /// 突き合わせは旧 program の鍵の索引 ([`ProgramKeys`]、compile 時に作ってある) — device や chain の数に上限が
    /// 無いので、入れ替わった / 消えた要素があっても二乗にしない。
    pub fn adopt_state_from(&mut self, old: &mut ChainProgram) {
        let keys = &old.state_keys;
        let mut hint = 0;
        for (i, key) in self.delay_keys.iter().enumerate() {
            if let Some(j) = keys.delay.find_near(&old.delay_keys, *key, hint) {
                self.delay_lines[i].adopt(&mut old.delay_lines[j]);
                hint = j + 1;
            }
        }
        hint = 0;
        for cs in &mut self.chains {
            if let Some(j) = keys.chains.find_near_by(cs.chain_id, hint, |j| old.chains.get(j).map(|o| o.chain_id)) {
                let o = &old.chains[j];
                cs.post_fx_l.copy_from_slice(&o.post_fx_l);
                cs.post_fx_r.copy_from_slice(&o.post_fx_r);
                cs.post_fader_l.copy_from_slice(&o.post_fader_l);
                cs.post_fader_r.copy_from_slice(&o.post_fader_r);
                hint = j + 1;
            }
        }
        // Parallel の走行状態 (gain match の追従値、 帯域分割のフィルタ状態) は Parallel id で。
        hint = 0;
        for rs in &mut self.parallels {
            if let Some(j) = keys.parallels.find_near_by(rs.parallel_id, hint, |j| old.parallels.get(j).map(|o| o.parallel_id)) {
                let o = &old.parallels[j];
                rs.in_ms = o.in_ms;
                rs.out_ms = o.out_ms;
                rs.match_gain = o.match_gain;
                if let (Some(s), Some(os)) = (rs.split.as_mut(), o.split.as_ref()) {
                    s.adopt_state_from(os);
                }
                hint = j + 1;
            }
        }
        // r.md #117: 鳴っているノートは plugin id で引き継ぐ (捨てると編集のたびに
        // per-note 変調が起点を失う)。
        hint = 0;
        for vt in &mut self.voices {
            if let Some(j) = keys.voices.find_near_by(vt.device_id, hint, |j| old.voices.get(j).map(|o| o.device_id)) {
                vt.adopt_state_from(&old.voices[j]);
                hint = j + 1;
            }
        }
        // r.md #129: 内蔵 device の DSP 状態は device id で (同じ種類のときだけ)。つまみのドラッグ中は
        // 編集のたびに再 compile されるので、ここで引き継がないとフィルタとコンプの平滑が毎回切れる。
        hint = 0;
        for ns in &mut self.natives {
            if let Some(j) = keys.natives.find_near_by(ns.device_id, hint, |j| old.natives.get(j).map(|o| o.device_id)) {
                ns.adopt_state_from(&mut old.natives[j]);
                hint = j + 1;
            }
        }
    }
}

/// [`run_chain_program`] に渡す、buffer 全体で共通の文脈。
#[derive(Clone, Copy)]
pub struct ProgramCtx<'a> {
    pub song: Option<&'a Song>,
    pub plugin_refs: &'a PluginRefs,
    /// この runner の plugin の依頼口 (op ごとに `slot()` で引く — 途中で pair が poison されたら借り替える)。
    pub worker_sync: Option<PairLease<'a>>,
    pub sample_rate: u32,
    pub frames: u32,
    pub playing: bool,
    pub current_bpm: f32,
    pub playhead_beats: f64,
    pub loop_region: LoopRegion,
    pub recording_lanes: &'a std::collections::HashSet<(u32, AutomationTarget)>,
    pub mod_plane: ModTickPlaneRef<'a>,
    pub rows: TrackRows<'a>,
    /// この pass で捕捉した所有 track の Pre-FX snapshot (`ChainOp::Plugin::own_prefx_ports`
    /// の key)。Pre-FX の点より手前の区間ではチェーンの頭の音 (`execute::run_track_chain`)。 捕捉していない pass (master / group-with-instrument の pass 1) は `None`。
    pub own_pre_fx: Option<(&'a [f32], &'a [f32])>,
    /// r.md #129: 「聴き方・見方」(SC Listen / device scope)。書き出しは既定値。
    pub native: NativeIo<'a>,
    /// `song` と同じ snapshot の索引 (内蔵 device / Parallel / chain を id で引く。op ごとに device ツリーを歩かない)。
    pub index: &'a SongIndex,
    /// その program の持ち主 (track の位置 / master)。device 列と lane / routing の置き場はここから引く。
    pub owner: ParamStoreAt,
}

impl<'a> ProgramCtx<'a> {
    /// buffer の頭の絶対秒 (ボイスの起点と同じ軸)。
    pub(super) fn buffer_secs(&self) -> f64 {
        self.mod_plane.first_sample() as f64 / f64::from(self.sample_rate.max(1))
    }

    /// buffer の `frame` 番目の拍 (buffer の中のテンポは一定)。
    pub(super) fn beat_at(&self, frame: usize) -> f64 {
        self.playhead_beats + frame as f64 * f64::from(self.current_bpm) / (60.0 * f64::from(self.sample_rate.max(1)))
    }

    /// 持ち主の lane / routing の置き場 (`song` が無ければ空)。
    #[must_use]
    pub fn owner_store(&self) -> ParamStore<'a> {
        self.song.map_or_else(ParamStore::default, |s| self.index.store(s, self.owner))
    }
}

/// `program.ops[range]` を現在のバス (`bus_l/r` + `midi_a/b`) に対して走らせる。
/// 戻り値 = この区間で MIDI バスが (note_out device か Parallel の merge で) 置換されたか。
///
/// `midi_a` が現在の MIDI バス、`midi_b` は ping-pong 用の空き。
#[allow(clippy::too_many_arguments)]
pub fn run_chain_program(
    program: &mut ChainProgram,
    range: Range<usize>,
    bus_l: &mut [f32],
    bus_r: &mut [f32],
    midi_a: &mut Vec<TimedNoteEvent>,
    midi_b: &mut Vec<TimedNoteEvent>,
    ctx: &ProgramCtx<'_>,
) -> bool {
    let n = (ctx.frames as usize).min(bus_l.len()).min(bus_r.len());
    let ChainProgram {
        track_id,
        ops,
        parallels,
        chains,
        delay_lines,
        voices,
        natives,
        native_dry_l,
        native_dry_r,
        mix_dry,
        mix_ramp,
        listen_pending,
        after_instrument,
        note_path: path,
        ..
    } = program;
    let track_id = *track_id;
    let end = range.end.min(ops.len());
    let start = range.start.min(end);
    let mut midi_replaced = false;
    for op in &ops[start..end] {
        match op {
            ChainOp::Plugin { device_id, ports, own_prefx_ports, voice_slot } => {
                let vt = voices.get_mut(*voice_slot as usize);
                if run_plugin(
                    *device_id, *ports, *own_prefx_ports, track_id, bus_l, bus_r, midi_a, midi_b, n, ctx, vt, *path,
                ) {
                    midi_replaced = true;
                    *path = path_through(*path, *device_id);
                }
            }
            ChainOp::SkipNotes { voice_slot } => {
                if let Some(vt) = voices.get_mut(*voice_slot as usize) {
                    vt.skip(*path, ctx.buffer_secs(), midi_a);
                }
            }
            ChainOp::ParallelBegin { parallel_slot } => {
                let Some(rs) = parallels.get_mut(*parallel_slot as usize) else { continue };
                rs.in_l[..n].copy_from_slice(&bus_l[..n]);
                rs.in_r[..n].copy_from_slice(&bus_r[..n]);
                copy_midi(&mut rs.in_midi, midi_a);
                rs.sum_l[..n].fill(0.0);
                rs.sum_r[..n].fill(0.0);
                rs.merged_midi.clear();
                rs.any_midi_replaced = false;
                (rs.in_path, rs.out_path) = (*path, *path);
                let parallel_id = rs.parallel_id;
                let parallel = ctx.song.and_then(|s| ctx.index.parallel(s, parallel_id));
                // chain の solo は Parallel ごとに buffer 頭で 1 回だけ見る (`ChainEnd` ごとに全 chain を舐めない)。
                rs.any_chain_solo = parallel.is_some_and(|p| p.chains.iter().any(|c| c.solo));
                // r.md #112: 入力の分割。 帯域分割のクロスオーバーは automation / 変調 ramp に沿って動く。
                match rs.split.as_mut() {
                    Some(Splitter::Frequency3(bs)) => {
                        let (low, high) = parallel.map_or(common::model::Split::DEFAULT_FREQS, |r| r.split.freqs_or_default());
                        let edge = |e| TrackBuiltinParam::ParallelSplitFreq { parallel_id, edge: e };
                        fill_parallel_ramp(ctx, track_id, edge(SplitEdge::LowMid), low, &mut bs.low_ramp);
                        fill_parallel_ramp(ctx, track_id, edge(SplitEdge::MidHigh), high, &mut bs.high_ramp);
                        bs.process(ctx.sample_rate, &rs.in_l, &rs.in_r, n);
                    }
                    Some(Splitter::MidSide(ms)) => ms.process(&rs.in_l, &rs.in_r, n),
                    // r.md #114: アクティブ chain の位置 (automation + 変調の per-sample ramp) と
                    // クロスフェード時間は Song snapshot から live-read。
                    Some(Splitter::Selector(sel)) => {
                        let (pos, fade_ms) = selector_state(parallel);
                        let target = TrackBuiltinParam::ParallelSelect { parallel_id };
                        fill_parallel_ramp(ctx, track_id, target, pos, &mut sel.pos_ramp);
                        sel.process(ctx.sample_rate, fade_ms, &rs.in_l, &rs.in_r, &rs.in_midi, n);
                    }
                    None => {}
                }
            }
            ChainOp::ChainBegin { parallel_slot, chain_slot, output } => {
                let Some(rs) = parallels.get(*parallel_slot as usize) else { continue };
                match output.and_then(|k| rs.split.as_ref()?.output(k)) {
                    // 素材の音だけ: 入力は `ParallelEnd` で 1 回だけ足すので、chain には配らない。
                    _ if rs.sources => {
                        bus_l[..n].fill(0.0);
                        bus_r[..n].fill(0.0);
                    }
                    Some((l, r)) => {
                        bus_l[..n].copy_from_slice(&l[..n]);
                        bus_r[..n].copy_from_slice(&r[..n]);
                    }
                    None => {
                        bus_l[..n].copy_from_slice(&rs.in_l[..n]);
                        bus_r[..n].copy_from_slice(&rs.in_r[..n]);
                    }
                }
                // r.md #114: Selector は MIDI もアクティブ chain だけ (note-off は note-on を受けた
                // chain へ)。 他の配り方は全 chain が同じ MIDI を受ける。
                match (output, rs.split.as_ref()) {
                    (Some(k), Some(Splitter::Selector(sel))) => {
                        sel.copy_midi_for(*k, &rs.in_midi, midi_a);
                        *path = path_through(rs.in_path, chains.get(*chain_slot as usize).map_or(0, |c| c.chain_id));
                    }
                    _ => {
                        copy_midi(midi_a, &rs.in_midi);
                        *path = rs.in_path;
                    }
                }
                // ここから chain の区間。置換フラグは chain ごとに立て直す。
                midi_replaced = false;
            }
            ChainOp::ChainEnd {
                parallel_slot,
                chain_slot,
                parallel_id,
                chain_id,
                delay,
                snapshot_post_fx,
                snapshot_post_fader,
            } => {
                let (Some(rs), Some(cs)) =
                    (parallels.get_mut(*parallel_slot as usize), chains.get_mut(*chain_slot as usize))
                else {
                    continue;
                };
                // 並列 PDC: 短い chain を Parallel 内最大 latency に揃える。
                if let Some((line_idx, frames)) = delay
                    && let Some(line) = delay_lines.get_mut(*line_idx as usize)
                {
                    line.step_in_place(&mut bus_l[..n], &mut bus_r[..n], *frames as usize);
                }
                if *snapshot_post_fx {
                    cs.post_fx_l[..n].copy_from_slice(&bus_l[..n]);
                    cs.post_fx_r[..n].copy_from_slice(&bus_r[..n]);
                }
                if rs.sources {
                    // 素材の音だけ: chain の gain / pan / mute / solo を通さない。
                    if *snapshot_post_fader {
                        cs.post_fader_l[..n].copy_from_slice(&bus_l[..n]);
                        cs.post_fader_r[..n].copy_from_slice(&bus_r[..n]);
                    }
                    for i in 0..n {
                        rs.sum_l[i] += bus_l[i];
                        rs.sum_r[i] += bus_r[i];
                    }
                } else {
                    let (gain, pan, effective_mute) = resolve_chain_mixer(ctx, *parallel_id, *chain_id, rs.any_chain_solo);
                    fill_chain_ramps(ctx, track_id, *chain_id, gain, pan, cs);
                    mix_chain_into_sum(bus_l, bus_r, n, effective_mute, *snapshot_post_fader, cs, rs);
                }
                if midi_replaced {
                    append_midi(&mut rs.merged_midi, midi_a);
                    rs.any_midi_replaced = true;
                    rs.out_path = path_through(rs.out_path, *path);
                }
            }
            ChainOp::ParallelEnd { parallel_slot, parallel_id, input_delay } => {
                let Some(rs) = parallels.get_mut(*parallel_slot as usize) else { continue };
                if rs.sources {
                    // 素材の音だけ: 入力 (chain の最大 latency に揃える) + chain 出力の和。
                    bus_l[..n].copy_from_slice(&rs.in_l[..n]);
                    bus_r[..n].copy_from_slice(&rs.in_r[..n]);
                    if let Some((line_idx, frames)) = input_delay
                        && let Some(line) = delay_lines.get_mut(*line_idx as usize)
                    {
                        line.step_in_place(&mut bus_l[..n], &mut bus_r[..n], *frames as usize);
                    }
                    for i in 0..n {
                        bus_l[i] += rs.sum_l[i];
                        bus_r[i] += rs.sum_r[i];
                    }
                } else {
                    // 出力 trim (automation / 変調 ramp) × gain match (buffer 内で線形に追従)。
                    let (out_gain, gain_match) = resolve_parallel_out(ctx, *parallel_id);
                    fill_parallel_out_ramp(ctx, track_id, *parallel_id, out_gain, rs);
                    apply_parallel_out(bus_l, bus_r, n, gain_match, ctx.sample_rate, rs);
                }
                if rs.any_midi_replaced {
                    rs.merged_midi.sort_unstable_by_key(|e| e.time);
                    copy_midi(midi_a, &rs.merged_midi);
                } else {
                    copy_midi(midi_a, &rs.in_midi);
                }
                // 外側の chain から見ると「この Parallel が MIDI を置換したか」。
                midi_replaced = rs.any_midi_replaced;
                *path = rs.out_path;
            }
            ChainOp::Native { native_slot, .. } => {
                let Some(ns) = natives.get_mut(*native_slot as usize) else { continue };
                super::native::run_native(
                    ns,
                    *native_slot,
                    (native_dry_l.as_mut_slice(), native_dry_r.as_mut_slice()),
                    listen_pending,
                    track_id,
                    bus_l,
                    bus_r,
                    n,
                    ctx,
                );
            }
            ChainOp::MixBegin { depth, device_id, has_delay } => {
                let Some(ms) = mix_dry.get_mut(*depth as usize) else { continue };
                ms.active = *has_delay || device_mix_moves(ctx, *device_id);
                if ms.active {
                    ms.dry_l[..n].copy_from_slice(&bus_l[..n]);
                    ms.dry_r[..n].copy_from_slice(&bus_r[..n]);
                }
            }
            ChainOp::MixEnd { depth, device_id, delay } => {
                let Some(ms) = mix_dry.get_mut(*depth as usize).filter(|ms| ms.active) else { continue };
                // 原音を device の latency に揃える。mix が 1 の間も進める (履歴を切らさない)。
                if let Some((line_idx, frames)) = delay
                    && let Some(line) = delay_lines.get_mut(*line_idx as usize)
                {
                    line.step_in_place(&mut ms.dry_l[..n], &mut ms.dry_r[..n], *frames as usize);
                }
                let base = device_mix_base(ctx, *device_id);
                fill_parallel_ramp(ctx, track_id, TrackBuiltinParam::DeviceMix { device_id: *device_id }, base, mix_ramp);
                let delta = ctx.native.is_delta(*device_id);
                let m = n.min(mix_ramp.len());
                apply_device_mix(&mut bus_l[..m], &mut bus_r[..m], &ms.dry_l, &ms.dry_r, &mix_ramp[..m], delta);
            }
            ChainOp::AfterInstrument { delay, .. } => {
                let Some((l, r)) = after_instrument.as_mut() else { continue };
                if let Some((line_idx, frames)) = delay
                    && let Some(line) = delay_lines.get_mut(*line_idx as usize)
                {
                    line.step_in_place(&mut l[..n], &mut r[..n], *frames as usize);
                }
                crate::mixer::add_into(&mut bus_l[..n], &l[..n]);
                crate::mixer::add_into(&mut bus_r[..n], &r[..n]);
            }
        }
    }
    midi_replaced
}

/// device の Mix の基準値を Song snapshot から live-read する (再 compile なしで効く)。無ければ 1。
fn device_mix_base(ctx: &ProgramCtx<'_>, device_id: u64) -> f32 {
    ctx.song.and_then(|s| ctx.index.device(s, device_id)).map_or(1.0, Device::mix)
}

/// この buffer で device の Mix が「1 のまま動かない」以外になりうるか: 基準値が 1 でない / Δ 試聴中 /
/// Mix を動かす lane か変調がある。どれでもなければ `MixBegin` / `MixEnd` は何もしない。
fn device_mix_moves(ctx: &ProgramCtx<'_>, device_id: u64) -> bool {
    if ctx.native.is_delta(device_id) || device_mix_base(ctx, device_id) != 1.0 {
        return true;
    }
    let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::DeviceMix { device_id });
    let store = ctx.owner_store();
    store.enabled_lane(&target).is_some() || !store.routings_for(&target).is_empty()
}

/// `MixEnd`: バス (エフェクト後) を原音と混ぜる。`delta` = 原音を引いた差分だけを残す (Δ 試聴)。
/// mix が buffer を通して 1 で `delta` でなければ何もしない (この段が無いのと bit 単位で同じ音)。
fn apply_device_mix(bus_l: &mut [f32], bus_r: &mut [f32], dry_l: &[f32], dry_r: &[f32], mix: &[f32], delta: bool) {
    if !delta && mix.iter().all(|&m| m == 1.0) {
        return;
    }
    let keep_dry = if delta { 0.0 } else { 1.0 };
    for (i, &m) in mix.iter().enumerate() {
        let m = m.clamp(0.0, 1.0);
        bus_l[i] = dry_l[i] * keep_dry + (bus_l[i] - dry_l[i]) * m;
        bus_r[i] = dry_r[i] * keep_dry + (bus_r[i] - dry_r[i]) * m;
    }
}

/// `ChainEnd`: chain の出力 (`bus`) に gain / pan / mute の ramp を掛けて Parallel の和へ足す。
/// `snapshot_post_fader` なら掛けた後の音を chain の PostFader tap に残す。
fn mix_chain_into_sum(
    bus_l: &[f32],
    bus_r: &[f32],
    n: usize,
    effective_mute: bool,
    snapshot_post_fader: bool,
    cs: &mut ChainScratch,
    rs: &mut ParallelScratch,
) {
    let ChainScratch { gain_ramp, pan_ramp, post_fader_l, post_fader_r, .. } = cs;
    let mut post_fader = snapshot_post_fader.then_some((post_fader_l, post_fader_r));
    let frame = |i: usize, (pl, pr): (f32, f32)| {
        let g = gain_ramp[i];
        if effective_mute { (0.0, 0.0) } else { (bus_l[i] * pl * g, bus_r[i] * pr * g) }
    };
    let mut put = |i: usize, (l, r): (f32, f32)| {
        if let Some((fl, fr)) = post_fader.as_mut() {
            fl[i] = l;
            fr[i] = r;
        }
        rs.sum_l[i] += l;
        rs.sum_r[i] += r;
    };
    // pan 則はトラックと同じ (中央 0 dB の等パワー則。空 chain 1 本の Parallel は素通しと同じ音量)。
    // 一定の buffer では三角関数をループの外で 1 回だけ計算する。
    match common::audio_render::constant_pan_gains(&pan_ramp[..n]) {
        Some(pan) => (0..n).for_each(|i| put(i, frame(i, pan))),
        None => (0..n).for_each(|i| put(i, frame(i, common::audio_render::pan_gains(pan_ramp[i])))),
    }
}

/// `ParallelEnd`: バス := chain の和 × 出力 trim ramp × gain match (buffer 内で線形に追従)。
fn apply_parallel_out(
    bus_l: &mut [f32],
    bus_r: &mut [f32],
    n: usize,
    gain_match: bool,
    sample_rate: u32,
    rs: &mut ParallelScratch,
) {
    let mg_from = rs.match_gain;
    let mg_to = if gain_match {
        rs.update_gain_match(n, sample_rate)
    } else {
        rs.in_ms = 0.0;
        rs.out_ms = 0.0;
        1.0
    };
    rs.match_gain = mg_to;
    let step = if n > 0 { (mg_to - mg_from) / n as f32 } else { 0.0 };
    for i in 0..n {
        let g = rs.out_gain_ramp[i] * (mg_from + step * (i as f32 + 1.0));
        bus_l[i] = rs.sum_l[i] * g;
        bus_r[i] = rs.sum_r[i] * g;
    }
}


/// `dst := src` (容量の範囲で。RT 確保なし — 両者とも `MAX_EVENTS` 容量で確保済み)。
fn copy_midi(dst: &mut Vec<TimedNoteEvent>, src: &[TimedNoteEvent]) {
    dst.clear();
    let cap = dst.capacity();
    dst.extend_from_slice(&src[..src.len().min(cap)]);
}

/// `dst += src` (容量の範囲で)。
fn append_midi(dst: &mut Vec<TimedNoteEvent>, src: &[TimedNoteEvent]) {
    let room = dst.capacity().saturating_sub(dst.len());
    dst.extend_from_slice(&src[..src.len().min(room)]);
}

/// chain の (gain, pan, effective_mute) を Song snapshot から live-read する
/// (track の M/S と同じく再 compile なしで効く)。snapshot が無ければ unity。
/// `any_chain_solo` は `ParallelBegin` が buffer 頭に見た「この Parallel のどれかの chain が solo」。
fn resolve_chain_mixer(ctx: &ProgramCtx<'_>, parallel_id: u64, chain_id: u64, any_chain_solo: bool) -> (f32, f32, bool) {
    let Some(chain) = ctx.song.and_then(|s| ctx.index.chain_in(s, parallel_id, chain_id)) else {
        return (1.0, 0.0, false);
    };
    let effective_mute = chain.muted || (any_chain_solo && !chain.solo);
    (chain.gain, chain.pan, effective_mute)
}

/// Parallel の (out_gain, gain_match) を Song snapshot から live-read する。無ければ unity / off。
fn resolve_parallel_out(ctx: &ProgramCtx<'_>, parallel_id: u64) -> (f32, bool) {
    ctx.song
        .and_then(|s| ctx.index.parallel(s, parallel_id))
        .map_or((1.0, false), |r| (r.out_gain, r.gain_match))
}

/// r.md #114: Selector の (アクティブ chain の位置, クロスフェード ms) を Song snapshot から
/// live-read する。 snapshot に無い / `Selector` でなければ (中央, 既定)。
fn selector_state(parallel: Option<&common::model::Parallel>) -> (f32, f32) {
    use common::model::Split;
    parallel.map_or((0.5, Split::DEFAULT_SELECTOR_FADE_MS), |r| {
        (r.select_pos(), r.split.selector_fade_ms().unwrap_or(Split::DEFAULT_SELECTOR_FADE_MS))
    })
}

/// Parallel の builtin param (クロスオーバー周波数 / Selector の位置) の ramp を埋める
/// (`fill_parallel_out_ramp` と同じ経路)。 `constant` = snapshot の基準値。
fn fill_parallel_ramp(
    ctx: &ProgramCtx<'_>,
    track_id: u32,
    param: TrackBuiltinParam,
    constant: f32,
    buf: &mut [f32],
) {
    let n = (ctx.frames as usize).min(buf.len());
    let Some(song) = ctx.song else {
        buf[..n].fill(constant);
        return;
    };
    crate::automation::fill_target_ramp(
        song,
        track_id,
        ctx.owner_store(),
        ctx.rows,
        ctx.sample_rate,
        f64::from(ctx.current_bpm),
        ctx.playhead_beats,
        ctx.frames,
        AutomationTarget::TrackBuiltin(param),
        constant,
        buf,
        ctx.recording_lanes,
        ctx.mod_plane,
    );
}

/// Parallel の出力 trim ramp を埋める (`fill_chain_ramps` と同じ経路)。
fn fill_parallel_out_ramp(
    ctx: &ProgramCtx<'_>,
    track_id: u32,
    parallel_id: u64,
    out_gain: f32,
    rs: &mut ParallelScratch,
) {
    let n = (ctx.frames as usize).min(MAX_FRAMES);
    let Some(song) = ctx.song else {
        rs.out_gain_ramp[..n].fill(out_gain);
        return;
    };
    crate::automation::fill_target_ramp(
        song,
        track_id,
        ctx.owner_store(),
        ctx.rows,
        ctx.sample_rate,
        f64::from(ctx.current_bpm),
        ctx.playhead_beats,
        ctx.frames,
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ParallelOutGain { parallel_id }),
        out_gain,
        &mut rs.out_gain_ramp,
        ctx.recording_lanes,
        ctx.mod_plane,
    );
}

/// chain の gain / pan ramp を埋める (automation lane + 変調、`SendGain` と同じ
/// per-sample 経路)。lane / routing の store は所有 track (master は song 側)。
fn fill_chain_ramps(
    ctx: &ProgramCtx<'_>,
    track_id: u32,
    chain_id: u64,
    gain: f32,
    pan: f32,
    cs: &mut ChainScratch,
) {
    let n = (ctx.frames as usize).min(MAX_FRAMES);
    let Some(song) = ctx.song else {
        cs.gain_ramp[..n].fill(gain);
        cs.pan_ramp[..n].fill(pan);
        return;
    };
    crate::automation::fill_target_ramp(
        song,
        track_id,
        ctx.owner_store(),
        ctx.rows,
        ctx.sample_rate,
        f64::from(ctx.current_bpm),
        ctx.playhead_beats,
        ctx.frames,
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ChainGain { chain_id }),
        gain,
        &mut cs.gain_ramp,
        ctx.recording_lanes,
        ctx.mod_plane,
    );
    crate::automation::fill_target_ramp(
        song,
        track_id,
        ctx.owner_store(),
        ctx.rows,
        ctx.sample_rate,
        f64::from(ctx.current_bpm),
        ctx.playhead_beats,
        ctx.frames,
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ChainPan { chain_id }),
        pan,
        &mut cs.pan_ramp,
        ctx.recording_lanes,
        ctx.mod_plane,
    );
}

/// 1 plugin を現在のバスへ dispatch する (v23 の port 直結規則)。戻り値 = note_out で
/// MIDI バスを置換したか。
#[allow(clippy::too_many_arguments)]
fn run_plugin(
    device_id: u64,
    ports: PortConfig,
    own_prefx_ports: u8,
    track_id: u32,
    bus_l: &mut [f32],
    bus_r: &mut [f32],
    midi_a: &mut Vec<TimedNoteEvent>,
    midi_b: &mut Vec<TimedNoteEvent>,
    n: usize,
    ctx: &ProgramCtx<'_>,
    mut voices: Option<&mut VoiceTable>,
    note_path: u64,
) -> bool {
    // quarantine / poison gate — 通らない device は pd にも触らない
    // (並行 process との race 回避、`execute.rs` 冒頭の contract 参照)。
    let usable = ctx.plugin_refs.get(&device_id).and_then(|entry| {
        let lease = ctx.worker_sync?;
        let ws = lease.slot()?;
        super::execute::pair_usable(ws, entry).then_some((entry, lease, ws))
    });
    let secs0 = ctx.buffer_secs();
    let Some((entry, lease, ws)) = usable else {
        if let Some(vt) = voices {
            vt.skip(note_path, secs0, midi_a);
        }
        return false;
    };
    let pd = entry.plugin_ref.data_mut();
    pd.prepare();
    pd.frames = ctx.frames;
    pd.playing = if ctx.playing { 1 } else { 0 };
    pd.sample_rate = ctx.sample_rate;
    super::execute::set_pd_transport(
        pd,
        ctx.song,
        ctx.current_bpm,
        ctx.playhead_beats,
        ctx.loop_region,
        ctx.rows.track(),
    );
    // ---- inputs: device の port を持つものだけ現在のバスを渡す ----
    // M1 (r.md #8): note を param automation より **先に** push する (events_in の
    // 溢れで NoteOff を落とさない)。
    // r.md #117: この plugin が受けるノートをボイス表に記録する (per-note 変調の起点)。
    let sr = f64::from(ctx.sample_rate.max(1));
    let beats_per_frame = f64::from(ctx.current_bpm) / (60.0 * sr);
    if ports.has_note_input {
        if let Some(vt) = voices.as_deref_mut() {
            // 期限で捨てる前に、届いていない note-off を送る。
            vt.hear(note_path, secs0, |v| pd.push_note_off(0, v.key, v.channel, v.note_id));
            vt.expire(secs0);
        }
        for ev in midi_a.iter() {
            let t = f64::from(ev.time);
            match ev.event {
                NoteTransition::On { note_id, key, velocity } => {
                    if let Some(vt) = voices.as_deref_mut() {
                        vt.note_on(note_id, key, 0, ctx.playhead_beats + t * beats_per_frame, secs0 + t / sr, velocity as f32);
                    }
                    pd.push_note_on(ev.time, key, velocity, 0, note_id)
                }
                NoteTransition::Off { note_id, key } => {
                    if let Some(vt) = voices.as_deref_mut() {
                        vt.note_off(note_id, key, secs0 + t / sr);
                    }
                    pd.push_note_off(ev.time, key, 0, note_id)
                }
            }
        }
    }
    if let Some(song) = ctx.song {
        let own_values = match ctx.index.device(song, device_id) {
            Some(Device::Plugin(p)) if p.song_owns_param_values() => Some(&p.param_values),
            _ => None,
        };
        crate::automation::fill_pd_param_events(
            pd,
            song,
            track_id,
            ctx.owner_store(),
            ctx.rows,
            device_id,
            ctx.sample_rate,
            f64::from(ctx.current_bpm),
            ctx.playhead_beats,
            ctx.frames,
            ctx.recording_lanes,
            ctx.mod_plane,
            voices.as_deref().filter(|v| !v.is_empty()),
            own_values,
        );
    }
    if ports.has_audio_input {
        pd.buffer_in[0][..n].copy_from_slice(&bus_l[..n]);
        pd.buffer_in[1][..n].copy_from_slice(&bus_r[..n]);
    }
    // 自 track の Pre-FX を key にする aux port: この pass の snapshot を直接載せる。
    if own_prefx_ports != 0 && let Some((pl, pr)) = ctx.own_pre_fx {
        let copy_n = n.min(pl.len()).min(pr.len());
        for port in 0..common::process_data::MAX_AUX_IN.min(8) {
            if own_prefx_ports & (1 << port) == 0 {
                continue;
            }
            pd.buffer_aux_in[port][0][..copy_n].copy_from_slice(&pl[..copy_n]);
            pd.buffer_aux_in[port][1][..copy_n].copy_from_slice(&pr[..copy_n]);
            pd.aux_in_active[port] = 1;
        }
    }
    if !super::execute::dispatch_bounded(lease, ws, entry) {
        return false;
    }
    // ---- outputs ----
    // r.md #117: plugin がボイスを閉じた通知 (`NoteEnd`) でボイス表から外す。
    if let Some(vt) = voices {
        let n_out = pd.n_events_out as usize;
        for ev in &pd.events_out[..n_out.min(pd.events_out.len())] {
            if ev.kind == EventKind::NoteEnd {
                vt.note_end(ev.note_id, ev.key, secs0 + f64::from(ev.time) / sr);
            }
        }
    }
    let mut replaced = false;
    if ports.has_note_output {
        midi_b.clear();
        let n_out = pd.n_events_out as usize;
        for ev in &pd.events_out[..n_out.min(pd.events_out.len())] {
            let timed = match ev.kind {
                EventKind::NoteOn => TimedNoteEvent {
                    time: ev.time,
                    event: NoteTransition::On {
                        note_id: ev.note_id,
                        key: ev.key,
                        velocity: ev.velocity,
                    },
                },
                EventKind::NoteOff => TimedNoteEvent {
                    time: ev.time,
                    event: NoteTransition::Off {
                        note_id: ev.note_id,
                        key: ev.key,
                    },
                },
                EventKind::ParamValue | EventKind::NoteEnd => continue,
            };
            if midi_b.len() < midi_b.capacity() {
                midi_b.push(timed);
            }
        }
        midi_b.sort_unstable_by_key(|e| e.time);
        std::mem::swap(midi_a, midi_b);
        replaced = true;
    }
    if ports.has_audio_output {
        if ports.has_audio_input {
            bus_l[..n].copy_from_slice(&pd.buffer_out[0][..n]);
            bus_r[..n].copy_from_slice(&pd.buffer_out[1][..n]);
        } else {
            for j in 0..n {
                bus_l[j] += pd.buffer_out[0][j];
                bus_r[j] += pd.buffer_out[1][j];
            }
        }
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::build_program;
    use crate::graph::compile::DeviceLatencies;
    use common::model::{Device, Parallel, ParallelChain, Track};
    use common::protocol::RenderScope;
    use std::collections::HashSet;

    fn parallel(id: u64, chains: Vec<ParallelChain>) -> Device {
        Device::Parallel(Parallel {
            id,
            name: "Parallel".into(),
            chains,
            bypassed: false,
            mix: 1.0,
            color: None,
            out_gain: 1.0,
            gain_match: false,
            split: common::model::Split::None,
        })
    }

    fn chain(id: u64, devices: Vec<Device>) -> ParallelChain {
        ParallelChain {
            id,
            devices,
            ..ParallelChain::new("c")
        }
    }

    fn hybrid(id: u64) -> Device {
        Device::Plugin(common::model::PluginInstance {
            id,
            hybrid_instrument: true,
            ..common::model::PluginInstance::new("rack".into(), common::plugin_format::PluginFormat::Clap)
        })
    }

    fn song_with(devices: Vec<Device>) -> Song {
        let t = Track { id: 1, devices, ..Track::default() };
        Song {
            tracks: vec![t],
            ..Song::default()
        }
    }

    /// plugin 無しで program を走らせる (dispatch 先が無いので `Plugin` op は素通し)。
    fn run(song: &Song, frames: u32, bus: &mut (Vec<f32>, Vec<f32>), midi: &mut Vec<TimedNoteEvent>) -> ChainProgram {
        run_scoped(song, RenderScope::Mix, &DeviceLatencies::new(), frames, bus, midi)
    }

    fn run_scoped(
        song: &Song,
        scope: RenderScope,
        latencies: &DeviceLatencies,
        frames: u32,
        bus: &mut (Vec<f32>, Vec<f32>),
        midi: &mut Vec<TimedNoteEvent>,
    ) -> ChainProgram {
        let built = build_program(&song.tracks[0].devices, 1, None, latencies, &HashSet::new(), scope, 48_000);
        let mut program = built.program;
        run_block(&mut program, song, NativeIo::default(), frames, bus, midi);
        program
    }

    /// 組んである program を 1 buffer 走らせる (`native` = 聴き方: Δ 試聴など)。
    fn run_block(
        program: &mut ChainProgram,
        song: &Song,
        native: NativeIo<'_>,
        frames: u32,
        bus: &mut (Vec<f32>, Vec<f32>),
        midi: &mut Vec<TimedNoteEvent>,
    ) {
        let mut midi_b = Vec::with_capacity(MAX_EVENTS);
        let len = program.ops.len();
        with_ctx(song, native, frames, |ctx| {
            run_chain_program(program, 0..len, &mut bus.0, &mut bus.1, midi, &mut midi_b, ctx);
        });
    }

    fn with_ctx(song: &Song, native: NativeIo<'_>, frames: u32, f: impl FnOnce(&ProgramCtx<'_>)) {
        let refs: PluginRefs = std::collections::HashMap::new();
        let lanes = HashSet::new();
        let ctx = ProgramCtx {
            song: Some(song),
            plugin_refs: &refs,
            worker_sync: None,
            sample_rate: 48_000,
            frames,
            playing: true,
            current_bpm: 120.0,
            playhead_beats: 0.0,
            loop_region: LoopRegion::default(),
            recording_lanes: &lanes,
            mod_plane: ModTickPlaneRef::default(),
            own_pre_fx: None,
            rows: TrackRows::default(),
            native,
            index: &SongIndex::build(song),
            owner: ParamStoreAt::Track(0),
        };
        f(&ctx);
    }

    /// Pre-FX の snapshot は楽器の直後 (焼いた楽器の音も入る)・後ろの FX (gain 0.5 の Parallel) の手前の音。
    #[test]
    fn pre_fx_snapshot_holds_the_instrument_sound_before_the_fx() {
        let song = song_with(vec![hybrid(5), parallel(10, vec![ParallelChain { gain: 0.5, ..chain(11, vec![]) }])]);
        let mut program =
            build_program(&song.tracks[0].devices, 1, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000).program;
        program.after_instrument.as_mut().unwrap().0[..8].fill(10.0);
        let (mut out, mut scratch) = (crate::mixer::TrackOut::new(), crate::mixer::TrackScratch::new());
        let len = program.ops.len();
        with_ctx(&song, NativeIo::default(), 8, |ctx| {
            crate::graph::execute::run_track_chain(&mut program, 0..len, &mut out, &mut scratch, true, ctx);
        });
        assert_eq!((out.pre_fx_l[..8].to_vec(), out.track_l[..8].to_vec()), (vec![10.0; 8], vec![5.0; 8]));
    }

    /// r.md #151: Mix は原音とエフェクト後の線形補間、Δ は「エフェクト後 − 原音」に Mix を掛けたもの。
    /// Mix 1 (Δ なし) はこの段が無いのと bit 単位で同じ。原音は device の latency ぶん遅れて混ざる。
    /// エフェクト = chain gain 0.5 の Parallel (中央 pan は unity なので エフェクト後 = 入力 × 0.5)。
    #[test]
    fn device_mix_blends_dry_and_wet_and_delta_leaves_only_the_difference() {
        let n = 8usize;
        let halving = |mix: f32| {
            let mut p = parallel(10, vec![ParallelChain { gain: 0.5, ..chain(11, vec![]) }]);
            p.as_parallel_mut().unwrap().mix = mix;
            song_with(vec![p])
        };
        let out = |mix: f32, delta: bool| {
            let song = halving(mix);
            let mut bus = ramp(n);
            let mut io = NativeIo::default();
            io.delta[3] = if delta { 10 } else { 0 };
            let built = build_program(&song.tracks[0].devices, 1, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000);
            let mut program = built.program;
            run_block(&mut program, &song, io, n as u32, &mut bus, &mut Vec::with_capacity(MAX_EVENTS));
            bus.0
        };
        let scaled = |k: f32| ramp(n).0.iter().map(|x| x * k).collect::<Vec<_>>();
        assert_eq!(out(1.0, false), scaled(0.5), "Mix 1 = エフェクト後だけ");
        assert_eq!(out(0.0, false), scaled(1.0), "Mix 0 = 原音だけ");
        assert_eq!(out(0.5, false), scaled(0.75));
        assert_eq!(out(1.0, true), scaled(-0.5), "Δ = エフェクト後 − 原音");
        assert_eq!(out(0.5, true), scaled(-0.25), "Δ にも Mix が掛かる");

        // latency のある device: 原音は同じだけ遅れて混ざる (Parallel の中に latency 3 の plugin。
        // dispatch 先が無いので plugin は素通し = エフェクト後は遅れない入力 × 0.5)。
        let fx = Device::Plugin(common::model::PluginInstance {
            id: 20,
            ..common::model::PluginInstance::new("p".into(), common::plugin_format::PluginFormat::Clap)
        });
        let mut p = parallel(10, vec![ParallelChain { gain: 0.5, ..chain(11, vec![fx]) }]);
        p.as_parallel_mut().unwrap().mix = 0.0;
        let song = song_with(vec![p]);
        let lat: DeviceLatencies = [(20, 3)].into();
        let mut bus = ramp(n);
        run_scoped(&song, RenderScope::Mix, &lat, n as u32, &mut bus, &mut Vec::with_capacity(MAX_EVENTS));
        assert_eq!(bus.0, vec![0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0], "原音が 3 サンプル遅れる");
    }

    fn ramp(n: usize) -> (Vec<f32>, Vec<f32>) {
        ((0..n).map(|i| i as f32).collect(), (0..n).map(|i| -(i as f32)).collect())
    }

    /// 素材の音だけを描く Parallel (`RenderScope::Sources`): どの配り方でも入力は 1 回だけ通り、chain の
    /// gain / pan / mute・出力 trim・gain match・帯域分割 / Mid-Side は掛からない (同じ Parallel を `Mix` で描くと
    /// 入力とは違う音になることも確かめる)。
    #[test]
    fn sources_scope_passes_the_parallel_input_once_without_its_mixing_stages() {
        use common::model::Split;
        let mixing = |split: Split, n_chains: u64| {
            let chains = (0..n_chains)
                .map(|k| ParallelChain { gain: 0.5, pan: -0.7, muted: k == 1, ..chain(11 + k, vec![]) })
                .collect();
            let mut p = parallel(10, chains);
            let r = p.as_parallel_mut().unwrap();
            r.split = split;
            r.out_gain = 0.25;
            r.gain_match = true;
            song_with(vec![p])
        };
        let cases = [
            ("None", mixing(Split::None, 2)),
            ("Frequency3 + 素通し chain", mixing(Split::DEFAULT_FREQUENCY3, 4)),
            ("MidSide", mixing(Split::MidSide, 2)),
            ("Selector", mixing(Split::Selector { active_chain: 12, fade_ms: 0.0 }, 3)),
        ];
        for (name, song) in &cases {
            let input = ramp(64);
            let mut midi = Vec::with_capacity(MAX_EVENTS);
            let mut bus = input.clone();
            run_scoped(song, RenderScope::Sources { through_instrument: false }, &DeviceLatencies::new(), 64, &mut bus, &mut midi);
            assert_eq!(bus, input, "{name}: 入力そのまま");
            let mut mixed = input.clone();
            run(song, 64, &mut mixed, &mut midi);
            assert_ne!(mixed, input, "{name}: 前提 — Mix では混ぜの段が掛かる");
        }
    }

    /// 素材の音だけを描く Parallel は、chain を通らない入力を chain の最大 latency (音源の報告値) に揃える。
    #[test]
    fn sources_scope_delays_the_parallel_input_to_the_longest_chain() {
        let instrument = Device::Plugin(common::model::PluginInstance {
            id: 5,
            ..common::model::PluginInstance::with_ports(
                "synth".into(),
                common::plugin_format::PluginFormat::Clap,
                PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() },
            )
        });
        let song = song_with(vec![parallel(10, vec![chain(11, vec![instrument]), chain(12, vec![])])]);
        let mut lat = DeviceLatencies::new();
        lat.insert(5, 4);
        let input = ramp(16);
        let mut bus = input.clone();
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        run_scoped(&song, RenderScope::Sources { through_instrument: false }, &lat, 16, &mut bus, &mut midi);
        let delayed: Vec<f32> = (0..16).map(|i| if i < 4 { 0.0 } else { input.0[i - 4] }).collect();
        assert_eq!(bus.0, delayed, "音源の chain (latency 4) に揃えて 4 sample 遅れる");
    }

    /// `AfterInstrument`: 焼いた音は遅延を揃えてバスへ足され、手前の段 (gain 0.5 の Parallel) を通らない。
    #[test]
    fn after_instrument_audio_skips_the_devices_before_it() {
        let song = song_with(vec![parallel(10, vec![ParallelChain { gain: 0.5, ..chain(11, vec![hybrid(5)]) }])]);
        let mut program =
            build_program(&song.tracks[0].devices, 1, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000).program;
        program.align_after_instrument(2);
        let (l, r) = program.after_instrument.as_mut().unwrap();
        l[..8].fill(10.0);
        r[..8].fill(20.0);
        let mut bus = ramp(8);
        run_block(&mut program, &song, NativeIo::default(), 8, &mut bus, &mut Vec::with_capacity(MAX_EVENTS));
        let want = |k: f32, baked: f32| (0..8).map(|i| k * i as f32 + if i < 2 { 0.0 } else { baked }).collect::<Vec<_>>();
        assert_eq!(bus, (want(0.5, 10.0), want(-0.5, 20.0)));
    }

    #[test]
    fn two_empty_chains_sum_to_twice_the_input() {
        let song = song_with(vec![parallel(10, vec![chain(11, vec![]), chain(12, vec![])])]);
        let mut bus = ramp(8);
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        run(&song, 8, &mut bus, &mut midi);
        assert_eq!(bus.0, (0..8).map(|i| 2.0 * i as f32).collect::<Vec<_>>());
        assert_eq!(bus.1, (0..8).map(|i| -2.0 * i as f32).collect::<Vec<_>>());
    }

    /// r.md #112: `Frequency3` の空 chain 3 本は帯域の和 = 入力 (振幅平坦)。 4 本目の空 chain を
    /// 足すと全帯域が 1 回余分に足されて 2x になる (= 4 本目は素通し入力を受けている)。
    #[test]
    fn frequency_split_with_three_empty_chains_is_transparent_and_a_fourth_chain_is_full_band() {
        fn steady_rms(song: &Song, f: f32) -> f32 {
            let sr = 48_000u32;
            let n = 960usize; // 20 ms: 50 / 700 / 8000 Hz の周期が整数個乗る
            let built =
                build_program(&song.tracks[0].devices, 1, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000);
            let mut program = built.program;
            let refs: PluginRefs = std::collections::HashMap::new();
            let lanes = HashSet::new();
            let ctx = ProgramCtx {
                song: Some(song),
                plugin_refs: &refs,
                worker_sync: None,
                sample_rate: sr,
                frames: n as u32,
                playing: true,
                current_bpm: 120.0,
                playhead_beats: 0.0,
                loop_region: LoopRegion::default(),
                recording_lanes: &lanes,
                mod_plane: ModTickPlaneRef::default(),
                own_pre_fx: None,
                rows: TrackRows::default(),
                native: NativeIo::default(),
                index: &SongIndex::build(song),
                owner: ParamStoreAt::Track(0),
            };
            let mut midi = Vec::with_capacity(MAX_EVENTS);
            let mut midi_b = Vec::with_capacity(MAX_EVENTS);
            let mut last = 0.0f32;
            for b in 0..(sr as usize / n) {
                let mut l: Vec<f32> = (0..n)
                    .map(|i| (std::f32::consts::TAU * f * ((b * n + i) as f32) / sr as f32).sin())
                    .collect();
                let mut r = l.clone();
                let len = program.ops.len();
                run_chain_program(&mut program, 0..len, &mut l, &mut r, &mut midi, &mut midi_b, &ctx);
                last = (l.iter().map(|x| x * x).sum::<f32>() / n as f32).sqrt();
            }
            last
        }
        let in_rms = std::f32::consts::FRAC_1_SQRT_2;
        let mut song = song_with(vec![parallel(10, vec![chain(11, vec![]), chain(12, vec![]), chain(13, vec![])])]);
        song.tracks[0].devices[0].as_parallel_mut().unwrap().split = common::model::Split::DEFAULT_FREQUENCY3;
        for f in [50.0f32, 700.0, 8_000.0] {
            let db = 20.0 * (steady_rms(&song, f) / in_rms).log10();
            assert!(db.abs() < 0.05, "f={f}: {db:.3} dB");
        }
        song.tracks[0].devices[0].as_parallel_mut().unwrap().chains.push(chain(14, vec![]));
        let db = 20.0 * (steady_rms(&song, 700.0) / in_rms).log10();
        assert!((db - 6.02).abs() < 0.1, "4 本目は全帯域 (+6 dB): {db:.3} dB");
    }

    /// r.md #112: `MidSide` の空 chain 2 本は `(M+S, M-S) = (L, R)` で入力そのまま。
    #[test]
    fn mid_side_split_with_two_empty_chains_is_transparent() {
        let mut song = song_with(vec![parallel(10, vec![chain(11, vec![]), chain(12, vec![])])]);
        song.tracks[0].devices[0].as_parallel_mut().unwrap().split = common::model::Split::MidSide;
        let mut bus = ramp(8);
        bus.1 = (0..8).map(|i| 0.25 * i as f32 + 1.0).collect(); // L と R を非対称に
        let expect = bus.clone();
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        run(&song, 8, &mut bus, &mut midi);
        for i in 0..8 {
            assert!((bus.0[i] - expect.0[i]).abs() < 1e-5, "L[{i}]: {} vs {}", bus.0[i], expect.0[i]);
            assert!((bus.1[i] - expect.1[i]).abs() < 1e-5, "R[{i}]: {} vs {}", bus.1[i], expect.1[i]);
        }
    }

    /// r.md #114: `Selector` の空 chain 2 本は **アクティブな 1 本だけ** が入力を受けるので和は
    /// 入力そのまま (`None` なら 2x)。 アクティブ chain を切り替えると `fade_ms` で線形に
    /// クロスフェードし (途中も和は入力)、 切替先の chain の PostFx tap がそれを示す。
    #[test]
    fn selector_feeds_only_the_active_chain_and_crossfades_on_switch() {
        let mut song = song_with(vec![parallel(10, vec![chain(11, vec![]), chain(12, vec![])])]);
        // 8 sample のフェード (48 kHz で 1/6 ms)。
        song.tracks[0].devices[0].as_parallel_mut().unwrap().split =
            common::model::Split::Selector { active_chain: 11, fade_ms: 8.0 / 48.0 };
        let taps: HashSet<(u64, common::model::TapPoint)> = [(12, common::model::TapPoint::PostFx)].into();
        let built = build_program(&song.tracks[0].devices, 1, None, &DeviceLatencies::new(), &taps, RenderScope::Mix, 48_000);
        let mut program = built.program;
        let refs: PluginRefs = std::collections::HashMap::new();
        let lanes = HashSet::new();
        let index = SongIndex::build(&song);
        fn ctx<'a>(
            song: &'a Song,
            index: &'a SongIndex,
            refs: &'a PluginRefs,
            lanes: &'a HashSet<(u32, AutomationTarget)>,
        ) -> ProgramCtx<'a> {
            ProgramCtx {
                song: Some(song),
                plugin_refs: refs,
                worker_sync: None,
                sample_rate: 48_000,
                frames: 16,
                playing: true,
                current_bpm: 120.0,
                playhead_beats: 0.0,
                loop_region: LoopRegion::default(),
                recording_lanes: lanes,
                mod_plane: ModTickPlaneRef::default(),
                own_pre_fx: None,
                rows: TrackRows::default(),
                native: NativeIo::default(),
                index,
                owner: ParamStoreAt::Track(0),
            }
        }
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        let mut midi_b = Vec::with_capacity(MAX_EVENTS);
        let len = program.ops.len();
        // 1 buffer 目: chain 11 がフェードイン (重みは 0 から)、 chain 12 は無音。
        let (mut l, mut r) = (vec![1.0f32; 16], vec![1.0f32; 16]);
        {
            let c = ctx(&song, &index, &refs, &lanes);
            run_chain_program(&mut program, 0..len, &mut l, &mut r, &mut midi, &mut midi_b, &c);
        }
        assert!((l[7] - 1.0).abs() < 1e-5 && (l[15] - 1.0).abs() < 1e-5, "8 sample で入力そのまま: {l:?}");
        assert!(program.chains[1].post_fx_l[..16].iter().all(|x| *x == 0.0), "chain 12 は無音");
        // 2 buffer 目: chain 12 へ切替 → 途中も和 = 入力、 chain 12 の入力が 0 → 1 に上がる。
        assert!(song.tracks[0].devices[0].as_parallel_mut().unwrap().set_active_chain(12));
        let (mut l, mut r) = (vec![1.0f32; 16], vec![1.0f32; 16]);
        {
            let c = ctx(&song, &index, &refs, &lanes);
            run_chain_program(&mut program, 0..len, &mut l, &mut r, &mut midi, &mut midi_b, &c);
        }
        for (i, x) in l.iter().enumerate() {
            assert!((x - 1.0).abs() < 1e-5, "切替中も和は入力 (i={i}): {x}");
        }
        let tap = &program.chains[1].post_fx_l;
        assert!((tap[3] - 0.5).abs() < 1e-5, "4 sample 目で半分: {}", tap[3]);
        assert!((tap[7] - 1.0).abs() < 1e-5 && (tap[15] - 1.0).abs() < 1e-5, "8 sample で全部: {tap:?}");
    }

    /// 渡されない plugin (ここでは worker が居ないので全部) も、鳴っているノートの note-off を覚える。Selector の中は経路が
    /// 別 = Parallel ごとバイパスされると、どの chain へ note-off が来るか分からなくなるので全部。
    #[test]
    fn note_offs_that_do_not_reach_a_plugin_are_remembered() {
        let synth = || {
            let mut d = hybrid(2);
            d.as_plugin_mut().unwrap().ports.has_note_input = true;
            d
        };
        let off = |note_id, key| TimedNoteEvent { time: 3, event: crate::sequencer::NoteTransition::Off { note_id, key } };
        // `heard` で届けたノート 1・2・3 (鍵 61・62・63) のうち、`events` の後に送るもの。
        let owed = |device: Device, heard: u64, events: &[TimedNoteEvent]| {
            let song = song_with(vec![device]);
            let mut p =
                build_program(&song.tracks[0].devices, 1, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000).program;
            p.voices[0].hear(heard, 0.0, |_| {});
            for id in 1..=3 {
                p.voices[0].note_on(id, 60 + id as u8, 0, 0.0, 0.0, 1.0);
            }
            let mut midi = Vec::with_capacity(MAX_EVENTS);
            midi.extend_from_slice(events);
            run_block(&mut p, &song, NativeIo::default(), 8, &mut ramp(8), &mut midi);
            let mut got = Vec::new();
            for _ in 0..2 {
                p.voices[0].hear(heard, 1.0, |v| got.push(v.note_id));
            }
            got
        };
        let bypassed = |mut d: Device| {
            d.set_bypassed(true);
            d
        };
        let selector = || {
            let mut d = parallel(10, vec![chain(11, vec![synth()]), chain(12, vec![])]);
            d.as_parallel_mut().unwrap().split = common::model::Split::DEFAULT_SELECTOR;
            d
        };
        let in_chain_11 = path_through(0, 11);
        // 3 は鍵を変えて鳴らし直された (新しい鍵の note-off では前の鍵は止まらない)。
        let events = [off(1, 61), off(3, 70)];
        assert_eq!(owed(synth(), 0, &events), [1], "読み込み中・隔離中");
        assert_eq!(owed(bypassed(synth()), 0, &events), [1]);
        assert_eq!(owed(bypassed(parallel(10, vec![chain(11, vec![synth()])])), 0, &events), [1]);
        assert_eq!(owed(synth(), 5, &[]), [1, 2, 3], "手前の MIDI を作る plugin が変わった");
        assert_eq!(owed(bypassed(synth()), 0, &[off(common::process_data::NOTE_ID_NONE, 62)]), [2], "番号の無い note-off は鍵で");
        assert_eq!(owed(selector(), in_chain_11, &events), [1]);
        assert_eq!(owed(bypassed(selector()), in_chain_11, &[]), [1, 2, 3]);
    }

    /// gain match: 空 chain 2 本 (和 = 2x) でも、 一定振幅を数秒流せば出力は入力と同じ
    /// レベルに戻る。 off なら 2x のまま。 out_gain は match の後に掛かる。
    #[test]
    fn gain_match_brings_a_two_chain_sum_back_to_the_input_level() {
        let mut song = song_with(vec![parallel(10, vec![chain(11, vec![]), chain(12, vec![])])]);
        song.tracks[0].devices[0].as_parallel_mut().unwrap().gain_match = true;
        // off 側の snapshot (後半で使う): out_gain 0.5、match off。
        let mut song_off = song.clone();
        {
            let r = song_off.tracks[0].devices[0].as_parallel_mut().unwrap();
            r.gain_match = false;
            r.out_gain = 0.5;
        }
        let frames = 256usize;
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        // 同じ program を buffer 跨ぎで回すため `run` ではなく手で組む (`run` は毎回 build する)。
        let built =
            build_program(&song.tracks[0].devices, 1, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000);
        let mut program = built.program;
        let refs: PluginRefs = std::collections::HashMap::new();
        let lanes = HashSet::new();
        let ctx = ProgramCtx {
            song: Some(&song),
            plugin_refs: &refs,
            worker_sync: None,
            sample_rate: 48_000,
            frames: frames as u32,
            playing: true,
            current_bpm: 120.0,
            playhead_beats: 0.0,
            loop_region: LoopRegion::default(),
            recording_lanes: &lanes,
            mod_plane: ModTickPlaneRef::default(),
            rows: TrackRows::default(),
            own_pre_fx: None,
            native: NativeIo::default(),
            index: &SongIndex::build(&song),
            owner: ParamStoreAt::Track(0),
        };
        let mut last = 0.0f32;
        // 3 秒ぶん (時定数 0.5 s の 6 倍) 流す。
        for _ in 0..(48_000 * 3 / frames) {
            let mut l = vec![0.5f32; frames];
            let mut r = vec![0.5f32; frames];
            let len = program.ops.len();
            run_chain_program(&mut program, 0..len, &mut l, &mut r, &mut midi, &mut Vec::with_capacity(MAX_EVENTS), &ctx);
            last = l[frames - 1];
        }
        assert!((last - 0.5).abs() < 0.01, "match 後の出力 = 入力 (0.5): {last}");

        // off に戻すと 2x へ戻る (数 buffer で追従)。 out_gain 0.5 は match の後に掛かる。
        let ctx = ProgramCtx { song: Some(&song_off), ..ctx };
        let mut last = 0.0f32;
        for _ in 0..8 {
            let mut l = vec![0.5f32; frames];
            let mut r = vec![0.5f32; frames];
            let len = program.ops.len();
            run_chain_program(&mut program, 0..len, &mut l, &mut r, &mut midi, &mut Vec::with_capacity(MAX_EVENTS), &ctx);
            last = l[frames - 1];
        }
        assert!((last - 0.5).abs() < 1e-4, "off: 2x × out_gain 0.5 = 0.5: {last}");
    }

    #[test]
    fn a_parallel_with_no_chains_passes_the_input_through() {
        let song = song_with(vec![parallel(10, vec![])]);
        let mut bus = ramp(8);
        let want = bus.clone();
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        let program = run(&song, 8, &mut bus, &mut midi);
        assert!(program.ops.is_empty(), "op を出さない: {:?}", program.ops.len());
        assert_eq!(bus, want);
    }

    #[test]
    fn chain_gain_pan_mute_and_solo_apply_per_chain() {
        let mut c1 = chain(11, vec![]);
        c1.gain = 0.5;
        let mut c2 = chain(12, vec![]);
        c2.muted = true;
        let mut c3 = chain(13, vec![]);
        c3.pan = -1.0; // 全部 L
        let song = song_with(vec![parallel(10, vec![c1, c2, c3])]);
        let mut bus = (vec![1.0; 4], vec![1.0; 4]);
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        run(&song, 4, &mut bus, &mut midi);
        let (pl, pr) = common::audio_render::pan_gains(-1.0);
        // c1: 0.5 (中央 = unity) / c2: 0 / c3: pan hard L (L=√2 = +3 dB, R=0)。
        let want_l = 0.5 + pl;
        let want_r = 0.5 + pr;
        for i in 0..4 {
            assert!((bus.0[i] - want_l).abs() < 1e-6, "L[{i}] = {}", bus.0[i]);
            assert!((bus.1[i] - want_r).abs() < 1e-6, "R[{i}] = {}", bus.1[i]);
        }

        // solo: c3 だけ鳴る。
        let mut song2 = song;
        let r = song2.tracks[0].devices[0].as_parallel_mut().unwrap();
        r.chains[2].solo = true;
        r.chains[1].muted = false;
        let mut bus = (vec![1.0; 4], vec![1.0; 4]);
        run(&song2, 4, &mut bus, &mut midi);
        assert!((bus.0[0] - pl).abs() < 1e-6);
        assert!((bus.1[0] - pr).abs() < 1e-6);
    }

    #[test]
    fn nested_parallel_sums_inner_chains_into_outer_chain() {
        // outer: [inner parallel (2 空 chain) , 空 chain] → 入力 x は inner で 2x、外側で 2x + x = 3x。
        let inner = parallel(20, vec![chain(21, vec![]), chain(22, vec![])]);
        let song = song_with(vec![parallel(10, vec![chain(11, vec![inner]), chain(12, vec![])])]);
        let mut bus = (vec![1.0; 4], vec![2.0; 4]);
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        run(&song, 4, &mut bus, &mut midi);
        assert_eq!(bus.0, vec![3.0; 4]);
        assert_eq!(bus.1, vec![6.0; 4]);
    }

    #[test]
    fn midi_passes_through_a_parallel_without_note_out_devices() {
        let song = song_with(vec![parallel(10, vec![chain(11, vec![]), chain(12, vec![])])]);
        let mut bus = (vec![0.0; 4], vec![0.0; 4]);
        let mut midi = Vec::with_capacity(MAX_EVENTS);
        midi.push(TimedNoteEvent {
            time: 3,
            event: NoteTransition::On { note_id: 1, key: 60, velocity: 1.0 },
        });
        run(&song, 4, &mut bus, &mut midi);
        // 置換した chain が無いので入力 MIDI が **1 回だけ** 素通し (2 倍にならない)。
        assert_eq!(midi.len(), 1);
        assert_eq!(midi[0].time, 3);
    }

    #[test]
    fn parallel_pdc_aligns_the_shorter_chain() {
        // chain 11 が 4 sample 遅い device を持つ (報告値のみ、実 device は無い) →
        // chain 12 (空) に 4 sample の delay が入る。impulse を入れて sum を見る。
        let mut lat = DeviceLatencies::new();
        lat.insert(5, 4);
        let latent = Device::Plugin(common::model::PluginInstance {
            id: 5,
            ..common::model::PluginInstance::new("latent".into(), common::plugin_format::PluginFormat::Clap)
        });
        let song = song_with(vec![parallel(10, vec![chain(11, vec![latent]), chain(12, vec![])])]);
        let built = build_program(&song.tracks[0].devices, 1, None, &lat, &HashSet::new(), RenderScope::Mix, 48_000);
        let mut program = built.program;
        let refs: PluginRefs = std::collections::HashMap::new();
        let lanes = HashSet::new();
        let ctx = ProgramCtx {
            song: Some(&song),
            plugin_refs: &refs,
            worker_sync: None,
            sample_rate: 48_000,
            frames: 8,
            playing: true,
            current_bpm: 120.0,
            playhead_beats: 0.0,
            loop_region: LoopRegion::default(),
            recording_lanes: &lanes,
            mod_plane: ModTickPlaneRef::default(),
            own_pre_fx: None,
            rows: TrackRows::default(),
            native: NativeIo::default(),
            index: &SongIndex::build(&song),
            owner: ParamStoreAt::Track(0),
        };
        let mut l = vec![0.0; 8];
        l[0] = 1.0;
        let mut r = l.clone();
        let mut a = Vec::with_capacity(MAX_EVENTS);
        let mut b = Vec::with_capacity(MAX_EVENTS);
        let len = program.ops.len();
        run_chain_program(&mut program, 0..len, &mut l, &mut r, &mut a, &mut b, &ctx);
        // chain 11: plugin は dispatch されない (素通し) → impulse @0。
        // chain 12: 4 sample 遅延 → impulse @4。合算 = [1,0,0,0,1,0,0,0]。
        assert_eq!(l, vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(r, l);
    }
}
