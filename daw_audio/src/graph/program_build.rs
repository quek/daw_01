//! `ChainProgram` の compile 側 (off-RT): device ツリー → 命令列 + scratch + 並列 PDC。
//! `docs/plan_parallel.md` §4.1 / §4.2。

use std::collections::{HashMap, HashSet};

use common::model::{Device, TapPoint, TapSource, after_instrument_index, pre_fx_index};
use common::protocol::RenderScope;

use super::compile::DeviceLatencies;
use super::delay_line::DelayLine;
use super::native::NativeScratch;
use super::program::{ChainOp, ChainProgram, ChainScratch, MixScratch, ParallelScratch, Pass1Role};
use super::voices::VoiceTable;
use crate::mixer::MAX_FRAMES;

/// chain の tap 点ごとの **track chain 起点からの相対 latency** (samples)。
/// sidechain / follower の source latency 計算に使う。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChainLatency {
    /// `PreFx` = Parallel 入力 (Parallel の手前までの累積)。
    pub parallel_input: u32,
    /// `PostFx` = chain の device 通過後 (PDC delay の前)。
    pub post_fx: u32,
    /// `PostFader` = 並列 PDC で Parallel 内最大に揃えた後。
    pub post_fader: u32,
}

/// [`build_program`] の結果。
pub struct BuiltProgram {
    pub program: ChainProgram,
    /// この device 列全体の latency (= 旧 `chain_latency`)。
    pub latency: u32,
    /// 列の頭から Pre-FX の点 (`ChainProgram::pre_fx_op`) までの latency。
    pub pre_fx_latency: u32,
    /// 列の頭から pass 1 の終わり (`ChainProgram::pass1_end`) までの latency。
    pass1_latency: u32,
    /// chain id → tap 点別 latency。
    pub chain_latency: HashMap<u64, ChainLatency>,
    /// chain id → slot 情報 (tap の `BufRef` 解決用)。
    pub chain_slots: HashMap<u64, ChainSlot>,
    /// r.md #129: 内蔵 device id → `ChainProgram::natives` の slot。op が出た device だけが載る
    /// (bypass 中の Parallel の中の native には op も slot も無い) ので、SC の tap を出せるかの判定にも使う。
    pub native_slots: HashMap<u64, u32>,
    /// 音を通す device (プラグイン / 内蔵) の id → 列の頭からその device までの latency。
    device_latency: HashMap<u64, u32>,
}

impl BuiltProgram {
    /// 音を通す device ごとの `(device id, 処理位置の遅れ)`。`pass1_input` / `pass2_input` = その pass で走る device から
    /// 見た列の頭の遅れ (楽器兼 group は子と合流する前後で違う)。
    pub fn device_positions(&self, pass1_input: u32, pass2_input: u32) -> impl Iterator<Item = (u64, u32)> + '_ {
        let pass1_end = match self.program.pass1_role {
            Pass1Role::Leaf => self.program.ops.len(),
            Pass1Role::GroupWithInstrument { .. } => self.program.pass1_end,
            Pass1Role::Bus | Pass1Role::Disabled => 0,
        };
        self.program.ops.iter().enumerate().filter_map(move |(at, op)| {
            let (&ChainOp::Native { device_id, .. } | &ChainOp::Plugin { device_id, .. }) = op else { return None };
            let input = if at < pass1_end { pass1_input } else { pass2_input };
            Some((device_id, input.saturating_add(*self.device_latency.get(&device_id)?)))
        })
    }

    /// pass 1 の役割を焼き、Pre-FX の点を役割に合わせる (off-RT)。
    /// - 入力を受けるバスはノートを受けない = 楽器が鳴らないので、チェーンの頭 (合流した音)。
    /// - 楽器兼 group は pass 2 の頭 = 子と合流した音 (後ろの楽器はノートを受けない)。main を子へ出す楽器の焼いた音は
    ///   そこで足すので、その直後。
    pub fn set_pass1_role(&mut self, role: Pass1Role) {
        self.program.pass1_role = role;
        match role {
            Pass1Role::Bus => (self.program.pre_fx_op, self.pre_fx_latency) = (0, 0),
            Pass1Role::GroupWithInstrument { .. } => {
                let head = self.program.pass1_end;
                let joins = matches!(self.program.ops.get(head), Some(ChainOp::AfterInstrument { .. }));
                (self.program.pre_fx_op, self.pre_fx_latency) = (head + usize::from(joins), self.pass1_latency);
            }
            Pass1Role::Leaf | Pass1Role::Disabled => {}
        }
    }
}

/// chain の program 内の位置。 `output` = r.md #112 `Split` でこの chain が受ける出力番号
/// (`PreFx` tap はその出力を指す)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainSlot {
    pub chain_slot: u32,
    pub parallel_slot: u32,
    pub output: Option<u8>,
}

/// plugin の op を出すか: bypass 中は出さない。`scope` がトラックの fx を通さない (`RenderScope::Sources`) なら、
/// 音声入力を持つ device (= 入ってくる音を加工する) も出さない — 音源 (音声入力を持たない device) は残す。
/// トラックの device に効く scope は [`scoped_devices`] で引く。
/// op と latency の会計はどちらもこれを引く (出さない device の latency を PDC に数えない)。
/// r.md #131: 読み込み中の plugin がトラックを待たせるかもこれを引く (`compile::executable_tracks`)。
pub(crate) fn plugin_in_scope(p: &common::model::PluginInstance, scope: RenderScope) -> bool {
    !p.bypassed && (scope.track_fx() || !p.ports.has_audio_input)
}

/// トラックの top-level の `devices` と、それぞれに効く scope。`RenderScope::Sources::through_instrument` は頭から
/// 主役の楽器までを With FX と同じに (混ぜも内蔵 device も) 通すので、そこだけ `PostFx`。
pub(crate) fn scoped_devices(devices: &[Device], scope: RenderScope) -> impl Iterator<Item = (&Device, RenderScope)> {
    let through = match scope {
        RenderScope::Sources { through_instrument: true } => after_instrument_index(devices).unwrap_or(0),
        _ => 0,
    };
    devices.iter().enumerate().map(move |(i, d)| (d, if i < through { RenderScope::PostFx } else { scope }))
}

/// 内蔵 device の latency (bypass 中も同じ — `run_native`)。op を出さない scope では 0。
fn native_latency_in_scope(nd: &common::model::NativeDevice, scope: RenderScope) -> u32 {
    if nd.id == 0 || !scope.track_fx() { 0 } else { crate::native_dsp::native_latency(&nd.params) as u32 }
}

/// `devices` (bypass 中と `scope` の外は除く) の直列 latency。Parallel は chain の最大。
pub fn program_latency(devices: &[Device], latencies: &DeviceLatencies, scope: RenderScope) -> u32 {
    devices.iter().fold(0u32, |acc, d| match d {
        Device::Plugin(p) => {
            if plugin_in_scope(p, scope) {
                acc.saturating_add(latencies.get(&p.id).copied().unwrap_or(0))
            } else {
                acc
            }
        }
        Device::Native(nd) => acc.saturating_add(native_latency_in_scope(nd, scope)),
        Device::Parallel(r) => {
            if r.bypassed {
                acc
            } else {
                acc.saturating_add(
                    r.chains
                        .iter()
                        .map(|c| program_latency(&c.devices, latencies, scope))
                        .max()
                        .unwrap_or(0),
                )
            }
        }
    })
}

/// `devices` を展開する。`split_top` = パラアウトの top-level split index
/// (`Track::paraout_split_device`、`None` = 全部 pass 1)。`taps` = 誰かが読む
/// `(chain_id, tap_point)` の集合 (snapshot flag に焼く)。`scope` = どの処理段を通すか
/// (通さない device の op を出さない / Parallel の混ぜ方 / フェーダーを掛けるか を program に焼く)。
pub fn build_program(
    devices: &[Device],
    track_id: u32,
    split_top: Option<u32>,
    latencies: &DeviceLatencies,
    taps: &HashSet<(u64, TapPoint)>,
    scope: RenderScope,
    sample_rate: u32,
) -> BuiltProgram {
    let mut program = ChainProgram::empty(track_id);
    program.fader = scope.fader();
    let mut chain_latency: HashMap<u64, ChainLatency> = HashMap::new();
    let mut chain_slots: HashMap<u64, ChainSlot> = HashMap::new();
    let mut native_slots: HashMap<u64, u32> = HashMap::new();
    let mut device_latency = HashMap::new();
    let mut b = Builder {
        program: &mut program,
        latencies,
        taps,
        scope,
        chain_latency: &mut chain_latency,
        chain_slots: &mut chain_slots,
        native_slots: &mut native_slots,
        device_latency: &mut device_latency,
        sample_rate,
        mix_depth: 0,
    };
    let mut acc = 0u32;
    let mut pass1_end: Option<(usize, u32)> = None;
    // master はクリップを鳴らさない。
    let after_instrument = after_instrument_index(devices).filter(|_| track_id != common::model::MASTER_TRACK_ID);
    // main を子トラックへ出す楽器は、pass 1 の終わりに自分のバスを空にする。焼いた音はその後 (pass 2) に足す。
    let after_split = split_top.filter(|_| common::model::paraout_main_to_child(devices));
    let after_instrument = after_instrument.map(|at| at.max(after_split.map_or(0, |s| s as usize)));
    let pre_fx = pre_fx_index(devices);
    let mut pre_fx_latency = 0;
    for (i, (d, device_scope)) in scoped_devices(devices, scope).enumerate() {
        b.scope = device_scope;
        acc = acc.saturating_add(b.emit_device(d, acc));
        let split_here = split_top == Some(i as u32 + 1);
        let before_op = b.program.ops.len();
        if after_instrument == Some(i + 1) {
            b.program.ops.push(ChainOp::AfterInstrument { latency: acc, delay: None });
            b.program.after_instrument = Some((vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]));
        }
        if split_here {
            pass1_end = Some((if after_split.is_some() { before_op } else { b.program.ops.len() }, acc));
        }
        if pre_fx == i + 1 {
            b.program.pre_fx_op = b.program.ops.len();
            pre_fx_latency = acc;
        }
    }
    let len = program.ops.len();
    let (pass1_end, pass1_latency) = pass1_end.unwrap_or((len, acc));
    program.pass1_end = pass1_end.min(len);
    // crossfade の dry 退避は内蔵 device が 1 つでもあるときだけ (op は直列なので 1 組)。
    if !program.natives.is_empty() {
        program.native_dry_l = vec![0.0; MAX_FRAMES];
        program.native_dry_r = vec![0.0; MAX_FRAMES];
    }
    if !program.mix_dry.is_empty() {
        program.mix_ramp = vec![1.0; MAX_FRAMES];
    }
    program.index_state_keys();
    BuiltProgram {
        program,
        latency: acc,
        pre_fx_latency,
        pass1_latency,
        chain_latency,
        chain_slots,
        native_slots,
        device_latency,
    }
}

struct Builder<'a> {
    program: &'a mut ChainProgram,
    latencies: &'a DeviceLatencies,
    taps: &'a HashSet<(u64, TapPoint)>,
    scope: RenderScope,
    chain_latency: &'a mut HashMap<u64, ChainLatency>,
    chain_slots: &'a mut HashMap<u64, ChainSlot>,
    native_slots: &'a mut HashMap<u64, u32>,
    device_latency: &'a mut HashMap<u64, u32>,
    /// セッションのサンプルレート (Reverb / Delay の遅延メモリの確保に要る)。
    sample_rate: u32,
    /// r.md #151: いま emit している device を包んでいる Mix の段の数 (`ChainOp::MixBegin::depth`)。
    mix_depth: u32,
}

impl Builder<'_> {
    /// `devices` を順に emit し、この列の latency を返す。`prefix` = 列の手前までの累積。
    fn emit_list(&mut self, devices: &[Device], prefix: u32) -> u32 {
        let mut acc = 0u32;
        for d in devices {
            acc = acc.saturating_add(self.emit_device(d, prefix.saturating_add(acc)));
        }
        acc
    }

    /// device 1 つを emit し、その latency を返す。r.md #151: Mix を持つ device ([`Device::has_mix`]) は
    /// `MixBegin` / `MixEnd` で挟む (bypass 中の plugin / Parallel は中身の無い段になる)。
    /// トラックの fx を通さない scope では挟まない (原音と混ぜるのは加工の一部)。
    fn emit_device(&mut self, d: &Device, prefix: u32) -> u32 {
        if !(self.scope.track_fx() && d.has_mix() && d.id() != 0) {
            return self.emit_device_ops(d, prefix);
        }
        let depth = self.mix_depth;
        let begin = self.program.ops.len();
        self.program.ops.push(ChainOp::MixBegin { depth, device_id: d.id(), has_delay: false });
        self.mix_depth += 1;
        let latency = self.emit_device_ops(d, prefix);
        self.mix_depth -= 1;
        // op を出さなかった device。bypass 中 (plugin / Parallel) は空の段を残す — 素通しの Δ は無音
        // (bypass 中も op を出す内蔵 device と同じ答え)。それ以外 (scope の外) は挟まない。
        if self.program.ops.len() == begin + 1 && !d.bypassed() {
            self.program.ops.pop();
            return latency;
        }
        // 原音を device の latency に揃える (key は device id — chain / Parallel の id と同じ空間で、
        // この scope では Parallel id の遅延線を他に置かない)。
        let delay = (latency > 0).then(|| {
            let line_idx = self.program.delay_lines.len() as u32;
            self.program.delay_lines.push(DelayLine::with_capacity(latency as usize + 1));
            self.program.delay_keys.push(d.id());
            (line_idx, latency)
        });
        self.program.ops[begin] = ChainOp::MixBegin { depth, device_id: d.id(), has_delay: delay.is_some() };
        self.program.ops.push(ChainOp::MixEnd { depth, device_id: d.id(), delay });
        while self.program.mix_dry.len() <= depth as usize {
            self.program.mix_dry.push(MixScratch::new());
        }
        latency
    }

    /// [`Self::emit_device`] の本体 (Mix の段を除いた device 自身の op)。
    fn emit_device_ops(&mut self, d: &Device, prefix: u32) -> u32 {
        match d {
            Device::Plugin(p) => {
                if !plugin_in_scope(p, self.scope) {
                    if p.bypassed {
                        self.skip_notes(d);
                    }
                    return 0;
                }
                let voice_slot = self.program.voices.len() as u32;
                self.program.voices.push(VoiceTable::new(p.id, true));
                self.program.ops.push(ChainOp::Plugin {
                    device_id: p.id,
                    ports: p.ports,
                    own_prefx_ports: own_prefx_ports(p, self.program.track_id),
                    voice_slot,
                });
                self.device_latency.insert(p.id, prefix);
                self.latencies.get(&p.id).copied().unwrap_or(0)
            }
            // r.md #129: 内蔵 device。bypass 中でも op を出す (実効 ON/OFF は RT が block 頭で解決し、
            // 切り替えは crossfade)。未採番 (id 0) は引き当てられないので出さない。
            // 内蔵 device はどれも入ってくる音を加工するので、トラックの fx を通さない scope では出さない。
            Device::Native(nd) => {
                if nd.id == 0 || !self.scope.track_fx() {
                    return 0;
                }
                let native_slot = self.program.natives.len() as u32;
                self.program.natives.push(NativeScratch::new(nd, self.program.track_id, self.sample_rate));
                self.device_latency.insert(nd.id, prefix);
                self.program.ops.push(ChainOp::Native { device_id: nd.id, native_slot });
                self.native_slots.insert(nd.id, native_slot);
                native_latency_in_scope(nd, self.scope)
            }
            Device::Parallel(r) => {
                // chain を全部消した Parallel は Live / Bitwig と同じく素通し (op を出さない =
                // 何も無いのと同じ)。 bypass も同じ。
                if r.bypassed || r.chains.is_empty() {
                    self.skip_notes(d);
                    return 0;
                }
                self.emit_parallel(r, prefix)
            }
        }
    }

    /// 鳴らさない device (バイパス中): 中の、ノートを受ける plugin に届かない note-off を覚える op だけを出す。
    fn skip_notes(&mut self, d: &Device) {
        match d {
            Device::Plugin(p) if p.ports.has_note_input => {
                let voice_slot = self.program.voices.len() as u32;
                self.program.voices.push(VoiceTable::new(p.id, false));
                self.program.ops.push(ChainOp::SkipNotes { voice_slot });
            }
            Device::Plugin(_) | Device::Native(_) => {}
            Device::Parallel(r) => r.chains.iter().flat_map(|c| &c.devices).for_each(|d| self.skip_notes(d)),
        }
    }

    /// Parallel 1 つを emit し、その latency (= chain の最大) を返す。
    ///
    /// トラックの fx を通さない scope (`RenderScope::Sources`) では「素材の音だけ」を描く Parallel にする
    /// (`program` の module doc)。帯域分割 / Mid-Side は入力の加工なので置かない。Selector は MIDI を
    /// アクティブ chain だけへ配る (= どの音源が鳴るか) ので残す。
    fn emit_parallel(&mut self, r: &common::model::Parallel, prefix: u32) -> u32 {
        let sources = !self.scope.track_fx();
        let split = match r.split {
            common::model::Split::Selector { .. } => r.split,
            _ if sources => common::model::Split::None,
            _ => r.split,
        };
        let parallel_slot = self.program.parallels.len() as u32;
        self.program.parallels.push(ParallelScratch::new(r.id, split, r.chains.len(), sources));
        self.program.ops.push(ChainOp::ParallelBegin { parallel_slot });
        let max = r
            .chains
            .iter()
            .map(|c| program_latency(&c.devices, self.latencies, self.scope))
            .max()
            .unwrap_or(0);
        for (k, c) in r.chains.iter().enumerate() {
            let chain_slot = self.program.chains.len() as u32;
            let output = split.output_of(k);
            self.program.chains.push(ChainScratch::new(c.id));
            self.chain_slots.insert(c.id, ChainSlot { chain_slot, parallel_slot, output });
            self.program.ops.push(ChainOp::ChainBegin { parallel_slot, chain_slot, output });
            let lat = self.emit_list(&c.devices, prefix);
            let delay = (max > lat).then(|| {
                let comp = max - lat;
                let line_idx = self.program.delay_lines.len() as u32;
                self.program.delay_lines.push(DelayLine::with_capacity(comp as usize + 1));
                self.program.delay_keys.push(c.id);
                (line_idx, comp)
            });
            self.chain_latency.insert(
                c.id,
                ChainLatency {
                    parallel_input: prefix,
                    post_fx: prefix.saturating_add(lat),
                    post_fader: prefix.saturating_add(max),
                },
            );
            self.program.ops.push(ChainOp::ChainEnd {
                parallel_slot,
                chain_slot,
                parallel_id: r.id,
                chain_id: c.id,
                delay,
                snapshot_post_fx: self.taps.contains(&(c.id, TapPoint::PostFx)),
                snapshot_post_fader: self.taps.contains(&(c.id, TapPoint::PostFader)),
            });
        }
        // 素材の音だけ: chain を通らない入力も chain の最大 latency に揃える (key は Parallel id)。
        let input_delay = (sources && max > 0).then(|| {
            let line_idx = self.program.delay_lines.len() as u32;
            self.program.delay_lines.push(DelayLine::with_capacity(max as usize + 1));
            self.program.delay_keys.push(r.id);
            (line_idx, max)
        });
        self.program.ops.push(ChainOp::ParallelEnd { parallel_slot, parallel_id: r.id, input_delay });
        max
    }
}

/// `ChainOp::Plugin::own_prefx_ports`: 自 track の Pre-FX を source にする aux port の bit 集合
/// (`SidechainTap` では運ばない = compile 側の `emit_aux_input_taps` が同じ条件で除外する)。
pub(crate) fn own_prefx_ports(p: &common::model::PluginInstance, track_id: u32) -> u8 {
    p.aux_inputs
        .iter()
        .take(common::process_data::MAX_AUX_IN.min(8))
        .enumerate()
        .filter(|(_, r)| {
            r.is_some_and(|r| r.tap.source == TapSource::Track(track_id) && r.tap.tap_point == TapPoint::PreFx)
        })
        .fold(0u8, |acc, (k, _)| acc | (1 << k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::{PluginInstance, Parallel, ParallelChain};
    use common::plugin_format::PluginFormat;

    fn plug(id: u64) -> Device {
        Device::Plugin(PluginInstance {
            id,
            ..PluginInstance::new(format!("p{id}"), PluginFormat::Clap)
        })
    }

    fn parallel(id: u64, chains: Vec<(u64, Vec<Device>)>) -> Device {
        Device::Parallel(Parallel {
            id,
            mix: 1.0,
            name: "Parallel".into(),
            chains: chains
                .into_iter()
                .map(|(cid, devices)| ParallelChain {
                    id: cid,
                    devices,
                    ..ParallelChain::new("c")
                })
                .collect(),
            bypassed: false,
            color: None,
            out_gain: 1.0,
            gain_match: false,
            split: common::model::Split::None,
        })
    }

    /// Mix の段 (r.md #151) を除いた op の並び (device ツリーの展開の形を見るテスト用)。
    fn op_kinds(p: &ChainProgram) -> Vec<String> {
        all_op_kinds(p).into_iter().filter(|k| !k.starts_with('M')).collect()
    }

    fn all_op_kinds(p: &ChainProgram) -> Vec<String> {
        p.ops
            .iter()
            .map(|op| match op {
                ChainOp::Plugin { device_id, .. } => format!("P{device_id}"),
                ChainOp::SkipNotes { voice_slot } => format!("S{voice_slot}"),
                ChainOp::ParallelBegin { parallel_slot } => format!("RB{parallel_slot}"),
                ChainOp::ChainBegin { chain_slot, .. } => format!("CB{chain_slot}"),
                ChainOp::ChainEnd { chain_slot, delay, .. } => match delay {
                    Some((_, f)) => format!("CE{chain_slot}d{f}"),
                    None => format!("CE{chain_slot}"),
                },
                ChainOp::ParallelEnd { parallel_slot, .. } => format!("RE{parallel_slot}"),
                ChainOp::Native { device_id, .. } => format!("N{device_id}"),
                ChainOp::AfterInstrument { latency, .. } => format!("AI{latency}"),
                ChainOp::MixBegin { depth, .. } => format!("MB{depth}"),
                ChainOp::MixEnd { depth, delay, .. } => match delay {
                    Some((_, f)) => format!("ME{depth}d{f}"),
                    None => format!("ME{depth}"),
                },
            })
            .collect()
    }

    /// r.md #151: 音声を加工する device (音声入出力のある plugin / 内蔵 / Parallel) は Mix の段で挟まれ、
    /// 入れ子は深さが 1 つずつ増える。音源 (音声入力の無い plugin) は挟まれず、bypass 中の plugin は
    /// 中身の無い段になる (素通しの Δ = 無音)。
    /// 原音は device の latency ぶん遅らせて揃える (device id で状態を移送)。素材だけを描く scope では挟まない。
    #[test]
    fn devices_that_process_audio_are_wrapped_in_mix_stages() {
        use common::model::{NativeDevice, NativeKind};
        use common::port_config::PortConfig;
        let with_ports = |id: u64, ports: PortConfig| {
            Device::Plugin(PluginInstance { id, ..PluginInstance::with_ports(format!("p{id}"), PluginFormat::Clap, ports) })
        };
        let fx = |id| with_ports(id, PortConfig { has_audio_input: true, has_audio_output: true, ..PortConfig::default() });
        let synth = |id| with_ports(id, PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() });
        let mut off = fx(5);
        off.set_bypassed(true);
        let devices = vec![
            synth(1),
            fx(2),
            parallel(10, vec![(11, vec![fx(3)])]),
            Device::Native(NativeDevice::new_builtin(NativeKind::Comp, 30)),
            off,
        ];
        let lat: DeviceLatencies = [(2, 64), (3, 100)].into();
        let b = build_program(&devices, 7, None, &lat, &HashSet::new(), RenderScope::Mix, 48_000);
        assert_eq!(
            all_op_kinds(&b.program),
            vec!["P1", "MB0", "P2", "ME0d64", "MB0", "RB0", "CB0", "MB1", "P3", "ME1d100", "CE0", "RE0", "ME0d100", "MB0", "N30", "ME0", "MB0", "ME0"]
        );
        assert_eq!(b.latency, 164, "Mix の段は latency を足さない");
        assert_eq!(b.program.mix_dry.len(), 2, "退避先は入れ子の深さぶん");
        assert_eq!(b.program.delay_keys, vec![2, 3, 10]);
        let sources = build_program(&devices, 7, None, &lat, &HashSet::new(), RenderScope::Sources { through_instrument: false }, 48_000);
        assert!(all_op_kinds(&sources.program).iter().all(|k| !k.starts_with('M')));
    }

    #[test]
    fn nested_parallel_expands_to_flat_ops_in_signal_order() {
        let devices = vec![
            plug(1),
            parallel(10, vec![(11, vec![plug(2), parallel(20, vec![(21, vec![plug(3)])])]), (12, vec![])]),
            plug(4),
        ];
        let b = build_program(&devices, 7, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000);
        assert_eq!(
            op_kinds(&b.program),
            vec![
                "P1", "RB0", "CB0", "P2", "RB1", "CB1", "P3", "CE1", "RE1", "CE0", "CB2", "CE2",
                "RE0", "P4"
            ]
        );
        assert_eq!(b.program.pass1_end, b.program.ops.len());
        assert_eq!(b.program.parallels.len(), 2);
        assert_eq!(b.program.chains.len(), 3);
    }

    #[test]
    fn parallel_pdc_delays_the_shorter_chain_and_reports_max() {
        let mut lat = DeviceLatencies::new();
        lat.insert(2, 100);
        lat.insert(3, 40);
        lat.insert(1, 5);
        let devices = vec![plug(1), parallel(10, vec![(11, vec![plug(2)]), (12, vec![plug(3)]), (13, vec![])])];
        let b = build_program(&devices, 7, None, &lat, &HashSet::new(), RenderScope::Mix, 48_000);
        assert_eq!(b.latency, 105, "5 + max(100, 40, 0)");
        assert_eq!(
            op_kinds(&b.program),
            vec!["P1", "RB0", "CB0", "P2", "CE0", "CB1", "P3", "CE1d60", "CB2", "CE2d100", "RE0"]
        );
        assert_eq!(b.program.delay_keys, vec![12, 13, 10], "chain 2 本の PDC + Parallel の Mix の原音 (r.md #151)");
        assert_eq!(
            b.chain_latency[&12],
            ChainLatency { parallel_input: 5, post_fx: 45, post_fader: 105 }
        );
    }

    #[test]
    fn bypassed_parallel_and_plugin_are_omitted() {
        let mut r = parallel(10, vec![(11, vec![plug(2)])]);
        r.set_bypassed(true);
        let mut p = plug(3);
        p.set_bypassed(true);
        let devices = vec![plug(1), r, p];
        let b = build_program(&devices, 7, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000);
        assert_eq!(op_kinds(&b.program), vec!["P1"]);
    }

    #[test]
    fn paraout_split_lands_after_the_top_level_device() {
        let devices = vec![plug(1), parallel(10, vec![(11, vec![plug(2)])]), plug(3)];
        let b = build_program(&devices, 7, Some(2), &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000);
        // P1 MB RB CB P2 CE RE ME | P3
        assert_eq!(b.program.pass1_end, 8);
    }

    /// r.md #112: `Frequency3` の Parallel は chain 1/2/3 に出力 0/1/2 (Low/Mid/High)、 4 本目は
    /// 素通し。 `MidSide` は 2 出力。 scratch に分割器が置かれ、 `Split::None` には置かれない。
    #[test]
    fn split_assigns_outputs_by_chain_order_and_allocates_the_splitter() {
        let mut split = parallel(10, vec![(11, vec![]), (12, vec![]), (13, vec![]), (14, vec![])]);
        split.as_parallel_mut().unwrap().split = common::model::Split::DEFAULT_FREQUENCY3;
        let mut ms = parallel(30, vec![(31, vec![]), (32, vec![]), (33, vec![])]);
        ms.as_parallel_mut().unwrap().split = common::model::Split::MidSide;
        let plain = parallel(20, vec![(21, vec![])]);
        // r.md #114: Selector は全 chain が出力 (chain 数に追従)。
        let mut sel = parallel(40, vec![(41, vec![]), (42, vec![]), (43, vec![])]);
        sel.as_parallel_mut().unwrap().split = common::model::Split::DEFAULT_SELECTOR;
        let b = build_program(&[split, ms, plain, sel], 7, None, &DeviceLatencies::new(), &HashSet::new(), RenderScope::Mix, 48_000);
        let outputs: Vec<Option<u8>> = b
            .program
            .ops
            .iter()
            .filter_map(|op| match op {
                ChainOp::ChainBegin { output, .. } => Some(*output),
                _ => None,
            })
            .collect();
        assert_eq!(
            outputs,
            vec![Some(0), Some(1), Some(2), None, Some(0), Some(1), None, None, Some(0), Some(1), Some(2)]
        );
        assert!(b.program.parallels[0].split.is_some());
        assert!(b.program.parallels[1].split.is_some());
        assert!(b.program.parallels[2].split.is_none());
        assert!(b.program.parallels[3].split.is_some());
        assert_eq!(b.chain_slots[&12].output, Some(1));
        assert_eq!(b.chain_slots[&14].output, None);
    }

    /// `RenderScope::Sources` の program: 音声入力を持つ plugin と内蔵 device の op を出さず (latency も数えない)、
    /// 音源 (音声入力を持たない plugin) は残す。Parallel は素材の音だけを描く形になり (帯域分割は置かず、Selector は
    /// MIDI の配り方として残す)、音源 chain の latency に入力を揃える遅延を持つ。フェーダーは掛けない。
    #[test]
    fn sources_scope_omits_processing_devices_and_bakes_the_parallel_shape() {
        use common::model::{NativeDevice, NativeKind, Split};
        use common::port_config::PortConfig;
        let with_ports = |id: u64, ports: PortConfig| {
            Device::Plugin(PluginInstance { id, ..PluginInstance::with_ports(format!("p{id}"), PluginFormat::Clap, ports) })
        };
        let fx = |id| with_ports(id, PortConfig { has_audio_input: true, has_audio_output: true, ..PortConfig::default() });
        let synth = |id| with_ports(id, PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() });
        let mut bands = parallel(10, vec![(11, vec![synth(3), fx(4)]), (12, vec![fx(5)]), (13, vec![])]);
        bands.as_parallel_mut().unwrap().split = Split::DEFAULT_FREQUENCY3;
        let mut selector = parallel(20, vec![(21, vec![synth(6)]), (22, vec![])]);
        selector.as_parallel_mut().unwrap().split = Split::DEFAULT_SELECTOR;
        let devices = vec![
            synth(1),
            fx(2),
            Device::Native(NativeDevice::new_builtin(NativeKind::Comp, 30)),
            bands,
            selector,
        ];
        let lat: DeviceLatencies = [(1, 7), (2, 100), (3, 40), (4, 1000), (5, 500), (6, 0)].into();

        let mix = build_program(&devices, 7, None, &lat, &HashSet::new(), RenderScope::Mix, 48_000);
        assert_eq!(mix.latency, 7 + 100 + 1040, "前提: Mix は全部数える");
        assert!(mix.program.fader && !mix.program.parallels[0].sources);

        let b = build_program(&devices, 7, None, &lat, &HashSet::new(), RenderScope::Sources { through_instrument: false }, 48_000);
        assert_eq!(
            op_kinds(&b.program),
            vec!["P1", "RB0", "CB0", "P3", "CE0", "CB1", "CE1d40", "CB2", "CE2d40", "RE0", "RB1", "CB3", "P6", "CE3", "CB4", "CE4", "RE1"],
            "fx と内蔵 device の op は出ない"
        );
        assert_eq!(b.latency, 7 + 40, "出さない device の latency は数えない");
        assert!(!b.program.fader, "フェーダーを掛けない");
        assert!(b.program.natives.is_empty());
        assert!(b.program.parallels.iter().all(|r| r.sources));
        assert!(b.program.parallels[0].split.is_none(), "帯域分割は置かない");
        assert!(b.program.parallels[1].split.is_some(), "Selector は MIDI の配り方として残す");
        let input_delays: Vec<Option<u32>> = b
            .program
            .ops
            .iter()
            .filter_map(|op| match op {
                ChainOp::ParallelEnd { input_delay, .. } => Some(input_delay.map(|(_, frames)| frames)),
                _ => None,
            })
            .collect();
        assert_eq!(input_delays, vec![Some(40), None], "入力を音源 chain の latency に揃える (0 なら無し)");
        assert!(b.program.delay_keys.contains(&10), "入力の遅延は Parallel id で状態を移送する");
    }

    /// 音声入力も持つ楽器 (`hybrid_instrument`) が主役のトラック: 焼いた音はその楽器の直後に、そこまでの latency と
    /// track の input delay ぶん遅れて入る (どの scope でも)。楽器まで通す焼き込みは、楽器までを全部通し、後ろの
    /// 加工は通さない。
    #[test]
    fn hybrid_instrument_is_rendered_through_and_its_baked_audio_joins_right_after_it() {
        use common::model::{NativeDevice, NativeKind};
        use common::port_config::PortConfig;
        let fx_ports = PortConfig { has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
        let hybrid = |id: u64, hybrid_instrument: bool| {
            let p = PluginInstance::with_ports(format!("p{id}"), PluginFormat::Clap, fx_ports);
            Device::Plugin(PluginInstance { id, hybrid_instrument, ..p })
        };
        let comp = |id| Device::Native(NativeDevice::new_builtin(NativeKind::Comp, id));
        let devices = vec![comp(30), parallel(10, vec![(11, vec![hybrid(1, true)])]), hybrid(2, false), comp(31)];
        let lat: DeviceLatencies = [(1, 5), (2, 100)].into();
        let build = |scope| build_program(&devices, 7, None, &lat, &HashSet::new(), scope, 48_000);

        let mut mix = build(RenderScope::Mix);
        assert_eq!(op_kinds(&mix.program), ["N30", "RB0", "CB0", "P1", "CE0", "RE0", "AI5", "P2", "N31"]);
        mix.program.align_after_instrument(3);
        let delay = mix.program.ops.iter().find_map(|op| match op {
            ChainOp::AfterInstrument { delay, .. } => *delay,
            _ => None,
        });
        assert_eq!(delay.map(|(_, frames)| frames), Some(8));

        let through = build(RenderScope::Sources { through_instrument: true });
        assert_eq!(op_kinds(&through.program), ["N30", "RB0", "CB0", "P1", "CE0", "RE0", "AI5"]);
        assert_eq!(through.latency, 5);
        assert!(!through.program.parallels[0].sources, "楽器を含む Parallel の混ぜも焼く");
        assert_eq!(build(RenderScope::Sources { through_instrument: false }).latency, 0);

        // マルチアウト: 楽器の main が自分のバスに残るなら pass 1 で (子の遅延に揃う前に) 足す。main を子へ出すなら、
        // pass 1 の終わりにバスが空になるので pass 2 で足す。
        let pass1 = |port: usize| {
            let mut devices = devices.clone();
            let route = common::model::AuxOutputRoute { dest_track: 9 };
            devices[2].as_plugin_mut().unwrap().aux_outputs = (0..=port).map(|k| (k == port).then_some(route)).collect();
            let p = build_program(&devices, 7, Some(3), &lat, &HashSet::new(), RenderScope::Mix, 48_000).program;
            let at = p.ops.iter().position(|op| matches!(op, ChainOp::AfterInstrument { .. })).unwrap();
            at < p.pass1_end
        };
        assert!(pass1(1));
        assert!(!pass1(0));
    }

    /// 楽器兼 group の Pre-FX は合流した直後 (pass 2 の頭。main を子へ出すなら、焼いた音を足した後)。後ろに別の楽器が
    /// 居ても動かない。同じ配線でも子の居ない leaf は楽器の直後のまま。
    #[test]
    fn a_group_with_instrument_taps_pre_fx_where_the_children_join() {
        use common::port_config::PortConfig;
        let synth_ports = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
        let synth = |id| Device::Plugin(PluginInstance { id, ..PluginInstance::with_ports("s".into(), PluginFormat::Clap, synth_ports) });
        let fx = Device::Native(common::model::NativeDevice::new_builtin(common::model::NativeKind::Comp, 30));
        let lat: DeviceLatencies = [(1, 5), (2, 100)].into();
        for port in [0usize, 1] {
            let mut drum = synth(1);
            let p = drum.as_plugin_mut().unwrap();
            let route = common::model::AuxOutputRoute { dest_track: 9 };
            (p.bypassed, p.hybrid_instrument) = (true, true);
            p.aux_outputs = (0..=port).map(|k| (k == port).then_some(route)).collect();
            let devices = [drum, fx.clone(), synth(2)];
            let mut b = build_program(&devices, 7, Some(1), &lat, &HashSet::new(), RenderScope::Mix, 48_000);
            assert_eq!(b.program.pre_fx_op, b.program.ops.len(), "leaf: 鳴っている楽器の直後");
            b.set_pass1_role(Pass1Role::GroupWithInstrument { main_to_child: port == 0 });
            let next = b.program.ops.iter().position(|op| matches!(op, ChainOp::MixBegin { device_id: 30, .. })).unwrap();
            assert_eq!((b.program.pre_fx_op, b.pre_fx_latency), (next, 0), "port {port}");
        }
    }

    #[test]
    fn tap_needs_are_baked_into_chain_end() {
        let devices = vec![parallel(10, vec![(11, vec![]), (12, vec![])])];
        let taps: HashSet<(u64, TapPoint)> = [(11, TapPoint::PostFx), (12, TapPoint::PostFader)].into();
        let b = build_program(&devices, 7, None, &DeviceLatencies::new(), &taps, RenderScope::Mix, 48_000);
        let ends: Vec<(bool, bool)> = b
            .program
            .ops
            .iter()
            .filter_map(|op| match op {
                ChainOp::ChainEnd { snapshot_post_fx, snapshot_post_fader, .. } => {
                    Some((*snapshot_post_fx, *snapshot_post_fader))
                }
                _ => None,
            })
            .collect();
        assert_eq!(ends, vec![(true, false), (false, true)]);
    }
}
