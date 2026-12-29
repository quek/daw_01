//! `ChainProgram` の compile 側 (off-RT): device ツリー → 命令列 + scratch (`docs/plan_parallel.md` §4.1 / §4.2)。
//!
//! 展開しながら、いまの所を流れる音とノートの位置 ([`Pos`]) を数え、同じ device に届くもの・並列の chain・Mix の原音を、
//! 一番遅いものに揃える遅延を置く (規則は `compile::wires` の module doc)。

use common::model::{AudioTap, AutomationLane, Device, ModRouting, Parallel, PluginInstance, Split, TapPoint, TapSource};
use common::model::{is_played, scoped_devices};
use common::port_config::PortConfig;
use common::process_data::MAX_AUX_IN;
use common::protocol::RenderScope;
use common::routing_deps::aux_consumer;
use common::song_index::ParamSubject;

use super::compile::wires::{PendingKey, Wires};
use super::delay_line::Delay;
use super::mix::program_tap_owner;
use super::native::NativeScratch;
use super::note_delay::NoteDelay;
use super::program::{ChainOp, ChainProgram, ChainScratch, KeyTo, LineKey, MixScratch, NoteInput, ParallelScratch};
use super::schedule::{BufRef, DelayKey, NodeOp};
use crate::mixer::MAX_FRAMES;

/// いまの所を流れる信号の位置 = 曲の位置からの遅れ (samples)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pos {
    pub audio: u32,
    /// `None` = ノートが流れない所 (合流した音を通す区間 / master)。
    pub notes: Option<u32>,
}

/// device に届く鍵 1 本。
struct KeyIn {
    src: BufRef,
    at: u32,
    to: KeyTo,
    port: u8,
}

/// 1 つの区間 (`compile::deps::Section` か master) の device 列を `program` へ展開する。
pub(super) struct Builder<'a, 'w, 's> {
    program: &'a mut ChainProgram,
    wires: &'a mut Wires<'w>,
    /// song-track index か `MASTER_OWNER`。
    owner: u32,
    /// 持ち主の lane / routing (内蔵 device の `can_activate`)。
    stores: (&'s [AutomationLane], &'s [ModRouting]),
    /// いま組んでいる top-level device に効く scope ([`scoped_devices`])。
    scope: RenderScope,
    /// 自トラックの Pre-FX の位置。点より手前では区間の頭 (`ProgramCtx::own_pre_fx` と同じ)、点が無い区間では `None`。
    pub own_pre_fx: Option<u32>,
    /// r.md #151: いま組んでいる device を包んでいる Mix の段の数 (`ChainOp::MixBegin::depth`)。
    mix_depth: u32,
    /// いまの chain (区間) の中で、ここまでにノートが置き換わったか。
    notes_replaced: bool,
}

impl<'a, 'w, 's> Builder<'a, 'w, 's> {
    pub fn new(
        program: &'a mut ChainProgram,
        wires: &'a mut Wires<'w>,
        owner: u32,
        stores: (&'s [AutomationLane], &'s [ModRouting]),
    ) -> Self {
        let scope = wires.scope;
        Self { program, wires, owner, stores, scope, own_pre_fx: None, mix_depth: 0, notes_replaced: false }
    }

    /// top-level の `devices[range]` を展開し、出口の位置を返す。`after_instrument` (焼いた楽器の音を足す点) と `pre_fx`
    /// (Pre-FX を取る点) = すぐ後ろの device の index (`range.end` = 最後の device の後。この区間に無ければ `None`)。
    pub fn section(
        &mut self,
        devices: &[Device],
        range: std::ops::Range<usize>,
        after_instrument: Option<usize>,
        pre_fx: Option<usize>,
        mut at: Pos,
    ) -> Pos {
        self.own_pre_fx = pre_fx.map(|_| at.audio);
        let mut scoped = scoped_devices(devices, self.scope).skip(range.start);
        for i in range.start..=range.end {
            if after_instrument == Some(i) {
                let delay = self.delay(LineKey::AfterInstrument, at.audio);
                self.program.ops.push(ChainOp::AfterInstrument { delay });
                self.program.after_instrument = Some((vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]));
            }
            if pre_fx == Some(i) {
                self.program.pre_fx_op = self.program.ops.len();
                self.own_pre_fx = Some(at.audio);
            }
            if i < range.end
                && let Some((d, scope)) = scoped.next()
            {
                self.scope = scope;
                at = self.device(d, at);
            }
        }
        at
    }

    /// device 1 つを展開する。`at` = 手前の位置、戻り値 = 通った後の位置。
    fn device(&mut self, d: &Device, at: Pos) -> Pos {
        if !is_played(d, self.scope) {
            // bypass 中は中身の無い Mix の段を残す — 素通しの Δ は無音 (op を出す内蔵 device の bypass と同じ答え)。
            return if d.bypassed() {
                self.mixed(d, at.audio, |b| {
                    b.bypass(d, at.notes.is_some());
                    at
                })
            } else {
                at
            };
        }
        match d {
            Device::Plugin(p) => {
                let voice_slot = self.program.note_inputs.len() as u32;
                self.program.note_inputs.push(NoteInput::new(p.id, true, None));
                let lag = self.wires.latencies.of(p.id);
                self.play(d, p.ports, lag, at, ChainOp::Plugin { device_id: p.id, ports: p.ports, voice_slot, delay: None, dry: None, at: 0 })
            }
            // 遅れは bypass 中も同じ (`run_native`)。
            Device::Native(nd) => {
                let native_slot = self.program.natives.len() as u32;
                self.program.natives.push(NativeScratch::new(nd, self.wires.sample_rate));
                let ports = PortConfig { has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
                let lag = crate::native_dsp::native_latency(&nd.params) as u32;
                self.play(d, ports, lag, at, ChainOp::Native { device_id: nd.id, native_slot, at: 0 })
            }
            Device::Parallel(r) => self.mixed(d, at.audio, |b| b.parallel(r, at)),
        }
    }

    /// バイパス中の device: 中の plugin ごとに [`ChainOp::Bypassed`] だけを出す。`flows` = ノートが流れてくるか。
    fn bypass(&mut self, d: &Device, flows: bool) {
        match d {
            Device::Plugin(p) => {
                let voice_slot = self.program.note_inputs.len() as u32;
                let notes = (flows && p.ports.has_note_input).then(|| NoteDelay::new(0));
                self.program.note_inputs.push(NoteInput::new(p.id, false, notes));
                let rings = !self.wires.latencies.plays_from_song(p.id);
                self.program.ops.push(ChainOp::Bypassed { device_id: p.id, voice_slot, rings });
            }
            Device::Native(_) => {}
            Device::Parallel(r) => r.chains.iter().flat_map(|c| &c.devices).for_each(|d| self.bypass(d, flows)),
        }
    }

    /// 遅れ `lag` の plugin / 内蔵 device を、届く音・ノート・鍵を揃えてから `op` で走らせる。
    ///
    /// 音声入力の無い device (音源) の音はバスへ足されるので、揃えるのは音源を **出た** 音とバスの音。曲の位置から自分で
    /// 音を作る plugin は、届くものに合わせて遅れないので、出た音の方を遅らせる。
    fn play(&mut self, d: &Device, ports: PortConfig, lag: u32, at: Pos, mut op: ChainOp) -> Pos {
        let keys = self.keys(d, &op);
        let notes = at.notes.filter(|_| ports.has_note_input);
        let audio = match (ports.has_audio_input, ports.has_audio_output) {
            (true, _) => at.audio,
            (false, true) => at.audio.saturating_sub(lag),
            (false, false) => 0,
        };
        let input = if self.wires.latencies.plays_from_song(d.id()) {
            0
        } else {
            keys.iter().map(|k| k.at).chain(notes).fold(audio, u32::max)
        };
        let output = input.saturating_add(lag);
        let bus = match (ports.has_audio_input, ports.has_audio_output) {
            (true, _) => input.max(at.audio),
            (false, true) => output.max(at.audio),
            (false, false) => at.audio,
        };
        let out = if ports.has_audio_output { output.max(at.audio) } else { bus };
        match &mut op {
            ChainOp::Plugin { voice_slot, delay, dry, at: here, .. } => {
                *here = input;
                *dry = self.delay(LineKey::Through(d.id()), out - bus);
                if ports.has_audio_output {
                    *delay = self.delay(LineKey::Out(d.id()), out - output);
                }
                if let Some(at) = notes {
                    self.program.note_inputs[*voice_slot as usize].delay = Some(NoteDelay::new(input.saturating_sub(at)));
                }
            }
            ChainOp::Native { at: here, .. } => *here = input,
            _ => {}
        }
        if let Some(delay) = self.delay(LineKey::Bus(d.id()), bus - at.audio) {
            self.program.ops.push(ChainOp::DelayAudio(delay));
        }
        for key in keys {
            self.deliver(d.id(), key, input);
        }
        self.wires.devices.insert(d.id(), input);
        self.notes_replaced |= ports.has_note_output;
        let after = Pos {
            audio: out,
            notes: if ports.has_note_output { Some(output) } else { at.notes },
        };
        self.mixed(d, bus, |b| {
            b.program.ops.push(op);
            after
        })
    }

    /// `d` に配線された鍵のうち、もう鳴らした所を読むもの。まだ鳴らしていない所を読む鍵は `Wires::settle` へ回す。
    /// 自トラックの出口はこの device の下流 (= feedback) なので読まない。
    fn keys(&mut self, d: &Device, op: &ChainOp) -> Vec<KeyIn> {
        let consumer = aux_consumer(d, self.stores.0, self.stores.1).filter(|c| !c.inactive);
        let routes = consumer.map_or(&[][..], |c| c.routes);
        let mut keys = Vec::new();
        for (port, route) in (0u8..).zip(routes.iter().take(MAX_AUX_IN)) {
            let Some(AudioTap { source, tap_point }) = route.map(|r| r.tap) else { continue };
            let to = match *op {
                ChainOp::Native { native_slot, .. } => KeyTo::Native { slot: native_slot },
                _ => KeyTo::Plugin { device_id: d.id(), port },
            };
            let found = if source == TapSource::Track(self.program.track_id) {
                let Some(at) = self.own_pre_fx.filter(|_| tap_point == TapPoint::PreFx) else { continue };
                Some((BufRef::PreFxScratch(self.owner), at))
            } else {
                self.wires.placed.get(&AudioTap::new(source, tap_point)).copied()
            };
            match found {
                Some((src, at)) => {
                    self.program.expect_key(to);
                    keys.push(KeyIn { src, at, to, port });
                }
                None => self.wires.pending.push(PendingKey { tap: AudioTap::new(source, tap_point), owner: self.owner, to }),
            }
        }
        keys
    }

    /// 鍵 1 本を、device の入力 `input` に揃えて届ける。同じ program の音は途中で確定するので program の op、別の program の
    /// 音はこの区間に入る前に届ける。
    fn deliver(&mut self, device_id: u64, KeyIn { src, at, to, port }: KeyIn, input: u32) {
        let late = input.saturating_sub(at);
        let mine = src == BufRef::PreFxScratch(self.owner) || program_tap_owner(src) == Some(self.owner);
        if mine {
            let delay = self.delay(LineKey::Key(device_id, port), late);
            self.program.ops.push(ChainOp::Key { src, to, delay });
        } else {
            let delay = self.wires.delay(DelayKey::Key { device_id, port }, late);
            self.wires.nodes.push(NodeOp::Key { src, owner: self.owner, to, delay });
        }
    }

    /// r.md #151: Mix を持つ device ([`Device::has_mix`]) の処理 `f` を `MixBegin` / `MixEnd` で挟み、原音 (位置 `from`) を
    /// `f` の出口に揃える。トラックの fx を通さない scope では挟まない (原音と混ぜるのは加工の一部)。
    fn mixed(&mut self, d: &Device, from: u32, f: impl FnOnce(&mut Self) -> Pos) -> Pos {
        if !(self.scope.track_fx() && d.has_mix() && d.id() != 0) {
            return f(self);
        }
        let (begin, depth, device_id) = (self.program.ops.len(), self.mix_depth, d.id());
        self.program.ops.push(ChainOp::MixBegin { depth, device_id, has_delay: false });
        self.mix_depth += 1;
        let out = f(self);
        self.mix_depth -= 1;
        let delay = self.delay(LineKey::Dry(device_id), out.audio - from);
        self.wires.knobs.insert(ParamSubject::DeviceMix(device_id), out);
        self.program.ops[begin] = ChainOp::MixBegin { depth, device_id, has_delay: delay.is_some() };
        self.program.ops.push(ChainOp::MixEnd { depth, device_id, delay });
        while self.program.mix_dry.len() <= depth as usize {
            self.program.mix_dry.push(MixScratch::new());
        }
        out
    }

    /// Parallel 1 つを展開し、一番遅い chain に揃える。
    ///
    /// トラックの fx を通さない scope (`RenderScope::Sources`) では「素材の音だけ」を描く Parallel にする
    /// (`program` の module doc)。帯域分割 / Mid-Side は入力の加工なので置かない。Selector は MIDI を
    /// アクティブ chain だけへ配る (= どの音源が鳴るか) ので残す。
    fn parallel(&mut self, r: &Parallel, at: Pos) -> Pos {
        let (owner, sources) = (self.owner, !self.scope.track_fx());
        let split = match r.split {
            Split::Selector { .. } => r.split,
            _ if sources => Split::None,
            _ => r.split,
        };
        let parallel_slot = self.program.parallels.len() as u32;
        self.program.parallels.push(ParallelScratch::new(r.id, split, r.chains.len(), sources));
        self.program.ops.push(ChainOp::ParallelBegin { parallel_slot });
        self.wires.knobs.insert(ParamSubject::Parallel(r.id), at);
        for (k, c) in r.chains.iter().enumerate() {
            let input = match split.output_of(k) {
                Some(output) => BufRef::ParallelOutput { owner, slot: parallel_slot, output },
                None => BufRef::ParallelInput { owner, slot: parallel_slot },
            };
            self.wires.place(TapSource::Chain(c.id), TapPoint::PreFx, input, at.audio);
        }
        let outer_replaced = self.notes_replaced;
        // chain ごとの (`ChainEnd` の op の番号, 出口の音の位置, 置き換えたノートの位置)。
        let mut ends: Vec<(usize, u32, Option<u32>)> = Vec::with_capacity(r.chains.len());
        for (k, c) in r.chains.iter().enumerate() {
            let chain_slot = self.program.chains.len() as u32;
            self.program.chains.push(ChainScratch::new(c.id));
            self.program.ops.push(ChainOp::ChainBegin { parallel_slot, chain_slot, output: split.output_of(k) });
            self.notes_replaced = false;
            let out = c.devices.iter().fold(at, |at, d| self.device(d, at));
            let source = TapSource::Chain(c.id);
            self.wires.place(source, TapPoint::PostFx, BufRef::ChainPostFx { owner, slot: chain_slot }, out.audio);
            self.wires.place(source, TapPoint::PostFader, BufRef::ChainPostFader { owner, slot: chain_slot }, out.audio);
            ends.push((self.program.ops.len(), out.audio, out.notes.filter(|_| self.notes_replaced)));
            // 遅延は全部の chain を組んでから、snapshot は読む op が出揃ってから (`ChainProgram::finish`) 焼く。
            self.program.ops.push(ChainOp::ChainEnd {
                parallel_slot,
                chain_slot,
                parallel_id: r.id,
                chain_id: c.id,
                delay: None,
                snapshot_post_fx: false,
                snapshot_post_fader: false,
            });
        }
        let audio = ends.iter().fold(at.audio, |max, &(_, out, _)| max.max(out));
        let notes = ends.iter().filter_map(|&(.., replaced)| replaced).max();
        for (c, &(op, out, replaced)) in r.chains.iter().zip(&ends) {
            let aligned = self.delay(LineKey::Chain(c.id), audio - out);
            if let ChainOp::ChainEnd { delay, chain_slot, .. } = &mut self.program.ops[op] {
                *delay = aligned;
                let lag = notes.zip(replaced).map(|(max, at)| max - at);
                self.program.chains[*chain_slot as usize].notes = lag.map(NoteDelay::new);
            }
        }
        // 素材の音だけ: chain を通らない入力も揃える。
        let input_delay = self.delay(LineKey::ParallelInput(r.id), if sources { audio - at.audio } else { 0 });
        self.program.ops.push(ChainOp::ParallelEnd { parallel_slot, parallel_id: r.id, input_delay });
        self.notes_replaced = outer_replaced || notes.is_some();
        Pos { audio, notes: notes.or(at.notes) }
    }

    fn delay(&mut self, key: LineKey, frames: u32) -> Option<Delay> {
        Delay::alloc(&mut self.program.delay_lines, &mut self.program.delay_keys, key, frames)
    }
}

#[cfg(test)]
mod tests {
    use common::model::{AuxInputRoute, AuxOutputRoute, NativeDevice, NativeKind, ParallelChain, Song, Track};
    use common::plugin_format::PluginFormat;

    use super::*;
    use crate::graph::schedule::Schedule;
    use crate::graph::{DeviceLatencies, LoadingDevices, compile_devices_for_test, compile_schedule};
    use crate::sequencer::{NoteTransition, TimedNoteEvent};

    const FX: PortConfig = PortConfig {
        has_note_input: false,
        has_note_output: false,
        has_audio_output: true,
        has_audio_input: true,
        has_video_input: false,
        has_video_output: false,
    };
    const SYNTH: PortConfig = PortConfig { has_note_input: true, has_audio_input: false, ..FX };

    fn plugin(id: u64, ports: PortConfig) -> PluginInstance {
        PluginInstance { id, ..PluginInstance::with_ports(format!("p{id}"), PluginFormat::Clap, ports) }
    }

    fn fx(id: u64) -> Device {
        Device::Plugin(plugin(id, FX))
    }

    fn synth(id: u64) -> Device {
        Device::Plugin(plugin(id, SYNTH))
    }

    fn native(id: u64) -> Device {
        Device::Native(NativeDevice::new_builtin(NativeKind::Comp, id))
    }

    fn off(mut d: Device) -> Device {
        d.set_bypassed(true);
        d
    }

    fn parallel(id: u64, chains: Vec<(u64, Vec<Device>)>) -> Device {
        split(id, Split::None, chains)
    }

    fn split(id: u64, split: Split, chains: Vec<(u64, Vec<Device>)>) -> Device {
        let chains = chains.into_iter().map(|(id, devices)| ParallelChain { id, devices, ..ParallelChain::new("c") }).collect();
        Device::Parallel(Parallel { id, chains, split, ..Parallel::new() })
    }

    fn build(devices: &[Device], latencies: &[(u64, u32)], scope: RenderScope) -> Schedule {
        compile_devices_for_test(devices, &latencies.iter().copied().collect(), scope)
    }

    /// パラアウトの楽器を持つ `devices` のトラックと、その子 (id 9)。
    fn build_kit(devices: Vec<Device>, latencies: &[(u64, u32)]) -> Schedule {
        let parent = Track { id: 1, devices, ..Track::default() };
        let child = Track { id: 9, parent_group_id: Some(1), ..Track::default() };
        let song = Song { tracks: vec![parent, child], ..Song::default() };
        let latencies: DeviceLatencies = latencies.iter().copied().collect();
        compile_schedule(&song, &latencies, &LoadingDevices::new(), 48_000, RenderScope::Mix).expect("compile")
    }

    /// `d` の出力 `port` (0 = main) を子へ流す。
    fn routed(mut d: Device, port: usize) -> Device {
        let route = |k| (k == port).then_some(AuxOutputRoute { dest_track: 9 });
        d.as_plugin_mut().unwrap().aux_outputs = (0..=port).map(route).collect();
        d
    }

    /// Mix の段 (r.md #151) を除いた op の並び。数字は device / slot、`d` の後は音の遅延、`n` の後は受け取るノートの遅延。
    fn op_kinds(p: &ChainProgram) -> Vec<String> {
        all_op_kinds(p).into_iter().filter(|k| !k.starts_with('M')).collect()
    }

    fn all_op_kinds(p: &ChainProgram) -> Vec<String> {
        let late = |name: String, delay: &Option<Delay>| delay.map_or(name.clone(), |d| format!("{name}d{}", d.frames));
        let kind = |op: &ChainOp| match op {
            ChainOp::Plugin { device_id, voice_slot, .. } => {
                let notes = p.note_inputs[*voice_slot as usize].delay.as_ref().filter(|q| q.frames > 0);
                notes.map_or(format!("P{device_id}"), |q| format!("P{device_id}n{}", q.frames))
            }
            ChainOp::Bypassed { voice_slot, .. } => format!("S{voice_slot}"),
            ChainOp::DelayAudio(delay) => format!("Ad{}", delay.frames),
            ChainOp::Key { delay, .. } => late("K".into(), delay),
            ChainOp::ParallelBegin { parallel_slot } => format!("RB{parallel_slot}"),
            ChainOp::ChainBegin { chain_slot, .. } => format!("CB{chain_slot}"),
            ChainOp::ChainEnd { chain_slot, delay, .. } => late(format!("CE{chain_slot}"), delay),
            ChainOp::ParallelEnd { parallel_slot, input_delay, .. } => late(format!("RE{parallel_slot}"), input_delay),
            ChainOp::Native { device_id, .. } => format!("N{device_id}"),
            ChainOp::AfterInstrument { delay } => late("AI".into(), delay),
            ChainOp::MixBegin { depth, .. } => format!("MB{depth}"),
            ChainOp::MixEnd { depth, delay, .. } => late(format!("ME{depth}"), delay),
        };
        p.ops.iter().map(kind).collect()
    }

    /// r.md #151: 音声を加工する device (音声入出力のある plugin / 内蔵 / Parallel) は Mix の段で挟まれ、
    /// 入れ子は深さが 1 つずつ増える。音源 (音声入力の無い plugin) は挟まれず、bypass 中の plugin は
    /// 中身の無い段になる (素通しの Δ = 無音)。
    /// 原音は device の latency ぶん遅らせて揃える (device id で状態を移送)。素材だけを描く scope では挟まない。
    #[test]
    fn devices_that_process_audio_are_wrapped_in_mix_stages() {
        let devices = [synth(1), fx(2), parallel(10, vec![(11, vec![fx(3)])]), native(30), off(fx(5))];
        let lat = [(2, 64), (3, 100)];
        let mix = build(&devices, &lat, RenderScope::Mix);
        let p = &mix.track_programs[0];
        assert_eq!(
            all_op_kinds(p),
            ["P1", "MB0", "P2", "ME0d64", "MB0", "RB0", "CB0", "MB1", "P3", "ME1d100", "CE0", "RE0", "ME0d100", "MB0", "N30", "ME0", "MB0", "S3", "ME0"]
        );
        assert_eq!(mix.tap_latency.tracks, [164], "Mix の段は latency を足さない");
        assert_eq!(p.mix_dry.len(), 2, "退避先は入れ子の深さぶん");
        use LineKey::{Dry, Through};
        assert_eq!(p.delay_keys, [Through(2), Dry(2), Through(3), Dry(3), Dry(10)]);
        let sources = build(&devices, &lat, RenderScope::Sources { through_instrument: false });
        assert!(all_op_kinds(&sources.track_programs[0]).iter().all(|k| !k.starts_with('M')));
    }

    #[test]
    fn nested_parallel_expands_to_flat_ops_in_signal_order() {
        let inner = parallel(20, vec![(21, vec![fx(3)])]);
        let devices = [fx(1), parallel(10, vec![(11, vec![fx(2), inner]), (12, vec![])]), fx(4)];
        let p = &build(&devices, &[], RenderScope::Mix).track_programs[0];
        assert_eq!(
            op_kinds(p),
            ["P1", "RB0", "CB0", "P2", "RB1", "CB1", "P3", "CE1", "RE1", "CE0", "CB2", "CE2", "RE0", "P4"]
        );
        assert_eq!((p.head_end, p.parallels.len(), p.chains.len()), (p.ops.len(), 2, 3));
    }

    #[test]
    fn parallel_pdc_delays_the_shorter_chain_and_reports_max() {
        let devices = [fx(1), parallel(10, vec![(11, vec![fx(2)]), (12, vec![fx(3)]), (13, vec![])])];
        let mix = build(&devices, &[(2, 100), (3, 40), (1, 5)], RenderScope::Mix);
        assert_eq!(mix.tap_latency.tracks, [105], "5 + max(100, 40, 0)");
        assert_eq!(
            op_kinds(&mix.track_programs[0]),
            ["P1", "RB0", "CB0", "P2", "CE0", "CB1", "P3", "CE1d60", "CB2", "CE2d100", "RE0"]
        );
    }

    /// 音源の音は、バスを通ってきた音と、音源から **出た** 所で揃う: 音源の遅れはノートを遅らせる量から差し引き、足りなければ
    /// バスを遅らせる。MIDI FX の遅れはノートだけに乗り、次の音源で音と揃う。
    #[test]
    fn an_instrument_lines_up_with_the_audio_it_joins() {
        const NOTE_FX: PortConfig = PortConfig { has_note_output: true, has_audio_output: false, ..SYNTH };
        let ops = |devices: &[Device], lat: &[(u64, u32)]| {
            let s = build(devices, lat, RenderScope::Mix);
            (op_kinds(&s.track_programs[0]), s.tap_latency.tracks[0])
        };
        let want = |ops: &[&str], out: u32| (ops.iter().map(ToString::to_string).collect::<Vec<_>>(), out);
        assert_eq!(ops(&[fx(1), synth(2)], &[(1, 100), (2, 30)]), want(&["P1", "P2n70"], 100));
        assert_eq!(ops(&[fx(1), synth(2)], &[(1, 30), (2, 100)]), want(&["P1", "Ad70", "P2"], 100));
        let arp = Device::Plugin(plugin(3, NOTE_FX));
        assert_eq!(ops(&[arp, synth(2)], &[(3, 50), (2, 10)]), want(&["P3", "Ad60", "P2"], 60));
    }

    /// ノートの待ち列は受け取る plugin の持ち物: 手前の device が変わっても、待っていた note-off は新しい遅れで届く。
    #[test]
    fn 待っているノートは手前の遅れが無くなっても届く() {
        const N: usize = 64;
        let off_at_4 = [TimedNoteEvent { time: 4, event: NoteTransition::Off { note_id: 7, key: 60 } }];
        fn queue(s: &mut Schedule) -> &mut NoteDelay {
            s.track_programs[0].note_inputs.iter_mut().find_map(|i| i.delay.as_mut()).expect("楽器が受け取る")
        }
        let mut late = build(&[fx(1), synth(2)], &[(1, 100)], RenderScope::Mix);
        assert_eq!(queue(&mut late).pass(0, &off_at_4, N), []);
        let mut now = build(&[off(fx(1)), synth(2)], &[(1, 100)], RenderScope::Mix);
        now.adopt_state_from(&mut late);
        assert_eq!(queue(&mut now).pass(0, &[], N), [TimedNoteEvent { time: 0, ..off_at_4[0] }]);
    }

    /// 別のトラックへ移した device は、状態を連れていく。鳴っているノートは次に受け取る buffer の頭で離し (元のトラックで
    /// 遅れを待っていた note-off はもう来ない)、内蔵 device の表示や平滑は続く。
    #[test]
    fn 別のトラックへ移した_device_は状態を連れていく() {
        let compiled = |left: Vec<Device>, right: Vec<Device>, disabled: bool| {
            let tracks = vec![Track { id: 1, devices: left, ..Track::default() }, Track { id: 2, devices: right, ..Track::default() }];
            let mut song = Song { tracks, ..Song::default() };
            song.set_tracks_enabled(&[2], !disabled);
            let latencies: DeviceLatencies = [(1, 100)].into_iter().collect();
            compile_schedule(&song, &latencies, &LoadingDevices::new(), 48_000, RenderScope::Mix).expect("compile")
        };
        let moved = |disabled| compiled(vec![fx(1)], vec![synth(5), synth(2), native(3)], disabled);
        let off = [TimedNoteEvent { time: 4, event: NoteTransition::Off { note_id: 7, key: 60 } }];
        for through_disabled in [false, true] {
            let mut old = compiled(vec![fx(1), synth(2), native(3)], vec![synth(5)], false);
            let input = old.track_programs[0].note_inputs.iter_mut().find(|i| i.voices.device_id == 2).expect("楽器");
            input.voices.note_on(7, 60, 0, 0.0, 0.0, 1.0);
            assert_eq!(input.delay.as_mut().expect("遅れを待つ").pass(0, &off, 64), [], "前提: note-off が待っている");
            old.track_programs[0].natives[0].readout = common::audio_bridge::NativeReadout::GainReduction(-3.0);

            let mut now = moved(through_disabled);
            now.adopt_state_from(&mut old);
            if through_disabled {
                let mut enabled = moved(false);
                enabled.adopt_state_from(&mut now);
                now = enabled;
            }
            let p = &mut now.track_programs[1];
            // 無効なトラックの内蔵 device は走らせる物を持たない (有効に戻すと初めから)。
            assert_eq!(p.natives[0].readout.gr_db(), if through_disabled { 0.0 } else { -3.0 });
            let mut left = Vec::new();
            for input in &mut p.note_inputs {
                let id = input.voices.device_id;
                (0..2).for_each(|_| input.voices.hear(0, 1.0, |v| left.push((id, v.note_id))));
            }
            assert_eq!(left, [(2, 7)], "1 回だけ離す。無効なトラックを通る: {through_disabled}");
        }
    }

    /// 前のブロックの音を読む鍵があるので、chain の途中と Parallel の入力の音は編集を跨いで残る。
    #[test]
    fn 編集しても前のブロックの途中の音は残る() {
        let devices = |gain| {
            let Device::Parallel(mut r) = parallel(10, vec![(11, vec![])]) else { unreachable!() };
            r.out_gain = gain;
            [Device::Parallel(r)]
        };
        let (mut old, mut new) = (build(&devices(1.0), &[], RenderScope::Mix), build(&devices(0.5), &[], RenderScope::Mix));
        let p = &mut old.track_programs[0];
        (p.parallels[0].in_l[3], p.chains[0].post_fx_r[4], p.chains[0].post_fader_l[5]) = (0.1, 0.2, 0.3);
        new.adopt_state_from(&mut old);
        let p = &new.track_programs[0];
        assert_eq!((p.parallels[0].in_l[3], p.chains[0].post_fx_r[4], p.chains[0].post_fader_l[5]), (0.1, 0.2, 0.3));
    }

    #[test]
    fn bypassed_devices_take_no_place_and_their_plugins_ring_out() {
        let devices = [fx(1), off(parallel(10, vec![(11, vec![fx(2)])])), off(fx(3))];
        let mix = build(&devices, &[(2, 100), (3, 100)], RenderScope::Mix);
        assert_eq!((op_kinds(&mix.track_programs[0]), mix.tap_latency.tracks), (["P1", "S1", "S2"].map(String::from).to_vec(), vec![0]));
    }

    #[test]
    fn paraout_split_lands_after_the_top_level_device() {
        let devices = vec![fx(1), parallel(10, vec![(11, vec![routed(synth(2), 1)])]), fx(3)];
        let p = &build_kit(devices, &[]).track_programs[0];
        // MB P1 ME MB RB CB P2 CE RE ME | MB P3 ME
        assert_eq!((p.head_end, p.ops.len()), (10, 13));
    }

    /// r.md #112: `Frequency3` の Parallel は chain 1/2/3 に出力 0/1/2 (Low/Mid/High)、 4 本目は
    /// 素通し。 `MidSide` は 2 出力。 scratch に分割器が置かれ、 `Split::None` には置かれない。
    #[test]
    fn split_assigns_outputs_by_chain_order_and_allocates_the_splitter() {
        let empty = |ids: std::ops::RangeInclusive<u64>| ids.map(|id| (id, vec![])).collect();
        let devices = [
            split(10, Split::DEFAULT_FREQUENCY3, empty(11..=14)),
            split(30, Split::MidSide, empty(31..=33)),
            parallel(20, empty(21..=21)),
            // r.md #114: Selector は全 chain が出力 (chain 数に追従)。
            split(40, Split::DEFAULT_SELECTOR, empty(41..=43)),
        ];
        let p = &build(&devices, &[], RenderScope::Mix).track_programs[0];
        let outputs = p.ops.iter().filter_map(|op| if let ChainOp::ChainBegin { output, .. } = op { Some(*output) } else { None });
        let want = [Some(0), Some(1), Some(2), None, Some(0), Some(1), None, None, Some(0), Some(1), Some(2)];
        assert_eq!(outputs.collect::<Vec<_>>(), want);
        assert_eq!(p.parallels.iter().map(|r| r.split.is_some()).collect::<Vec<_>>(), [true, true, false, true]);
    }

    /// `RenderScope::Sources` の program: 音声入力を持つ plugin と内蔵 device の op を出さず (latency も数えない)、
    /// 音源 (音声入力を持たない plugin) は残す。Parallel は素材の音だけを描く形になり (帯域分割は置かず、Selector は
    /// MIDI の配り方として残す)、音源 chain の latency に入力を揃える遅延を持つ。フェーダーは掛けない。
    #[test]
    fn sources_scope_omits_processing_devices_and_bakes_the_parallel_shape() {
        let bands = vec![(11, vec![synth(3), fx(4)]), (12, vec![fx(5)]), (13, vec![])];
        let devices = [
            synth(1),
            fx(2),
            native(30),
            split(10, Split::DEFAULT_FREQUENCY3, bands),
            split(20, Split::DEFAULT_SELECTOR, vec![(21, vec![synth(6)]), (22, vec![])]),
        ];
        let lat = [(1, 7), (2, 100), (3, 40), (4, 1000), (5, 500)];

        let mix = build(&devices, &lat, RenderScope::Mix);
        assert_eq!(mix.tap_latency.tracks, [7 + 100 + 1000], "前提: Mix は全部数える");
        assert!(mix.track_programs[0].fader && !mix.track_programs[0].parallels[0].sources);

        let sources = build(&devices, &lat, RenderScope::Sources { through_instrument: false });
        let p = &sources.track_programs[0];
        assert_eq!(
            op_kinds(p),
            ["Ad7", "P1", "RB0", "CB0", "Ad33", "P3", "CE0", "CB1", "CE1d33", "CB2", "CE2d33", "RE0d33", "RB1", "CB3", "P6n40", "CE3", "CB4", "CE4", "RE1"],
            "fx と内蔵 device の op は出ない。chain を通らない入力も音源の chain に揃える"
        );
        assert_eq!(sources.tap_latency.tracks, [40], "出さない device の latency は数えない");
        assert!(!p.fader, "フェーダーを掛けない");
        assert!(p.natives.is_empty());
        assert!(p.parallels.iter().all(|r| r.sources));
        assert!(p.parallels[0].split.is_none(), "帯域分割は置かない");
        assert!(p.parallels[1].split.is_some(), "Selector は MIDI の配り方として残す");
    }

    /// 音声入力も持つ楽器 (`hybrid_instrument`) が主役のトラック: 焼いた音はその楽器の直後に、そこまでの latency ぶん
    /// 遅れて入る (どの scope でも)。楽器まで通す焼き込みは、楽器までを全部通し、後ろの加工は通さない。
    #[test]
    fn hybrid_instrument_is_rendered_through_and_its_baked_audio_joins_right_after_it() {
        let lead = Device::Plugin(PluginInstance { hybrid_instrument: true, ..plugin(1, FX) });
        let devices = [native(30), parallel(10, vec![(11, vec![lead])]), fx(2), native(31)];
        let lat = [(1, 5), (2, 100)];
        let build = |scope| build(&devices, &lat, scope);

        let mix = build(RenderScope::Mix);
        assert_eq!(op_kinds(&mix.track_programs[0]), ["N30", "RB0", "CB0", "P1", "CE0", "RE0", "AId5", "P2", "N31"]);

        let through = build(RenderScope::Sources { through_instrument: true });
        let p = &through.track_programs[0];
        assert_eq!(op_kinds(p), ["N30", "RB0", "CB0", "P1", "CE0", "RE0", "AId5"]);
        assert_eq!(through.tap_latency.tracks, [5]);
        assert!(!p.parallels[0].sources, "楽器を含む Parallel の混ぜも焼く");
        assert_eq!(build(RenderScope::Sources { through_instrument: false }).tap_latency.tracks, [0]);

        // マルチアウト: 楽器の main が自分のバスに残るなら頭の区間で (子の遅延に揃う前に) 足す。main を子へ出すなら、
        // 合流で自分の音は消えるので後ろの区間で足す。
        let in_head = |port: usize| {
            let mut devices = devices.to_vec();
            devices[2] = routed(devices[2].clone(), port);
            let p = &build_kit(devices, &lat).track_programs[0];
            p.ops.iter().position(|op| matches!(op, ChainOp::AfterInstrument { .. })).unwrap() < p.head_end
        };
        assert!(in_head(1));
        assert!(!in_head(0));
    }

    /// 楽器兼 group の Pre-FX は合流した直後 (後ろの区間の頭。main を子へ出すなら、焼いた音を足した後)。後ろに別の楽器が
    /// 居ても動かない。同じ配線でも子の居ない leaf は楽器の直後のまま。
    #[test]
    fn a_group_with_instrument_taps_pre_fx_where_the_children_join() {
        let lead = Device::Plugin(PluginInstance { bypassed: true, hybrid_instrument: true, ..plugin(1, SYNTH) });
        let devices = |port| vec![routed(lead.clone(), port), native(30), synth(2)];
        for port in [0usize, 1] {
            let leaf = &build(&devices(port), &[], RenderScope::Mix).track_programs[0];
            assert_eq!(leaf.pre_fx_op, leaf.ops.len(), "leaf: 鳴っている楽器の直後");
            let kit = &build_kit(devices(port), &[(1, 5), (2, 100)]).track_programs[0];
            let next = kit.ops.iter().position(|op| matches!(op, ChainOp::MixBegin { device_id: 30, .. }));
            assert_eq!(Some(kit.pre_fx_op), next, "port {port}");
        }
    }

    /// 取る snapshot は、曲のどこかの op が読むものだけ。
    #[test]
    fn only_the_taps_something_reads_are_snapshotted() {
        let key = |id, chain, point| {
            let tap = AudioTap::new(TapSource::Chain(chain), point);
            Device::Native(NativeDevice { aux_input: Some(AuxInputRoute { tap }), ..NativeDevice::new_added(NativeKind::Comp, id, 2) })
        };
        let source = Track { id: 1, devices: vec![parallel(10, vec![(11, vec![]), (12, vec![])])], ..Track::default() };
        let devices = vec![key(30, 11, TapPoint::PostFx), key(31, 12, TapPoint::PostFader)];
        let song = Song { tracks: vec![source, Track { id: 2, devices, ..Track::default() }], ..Song::default() };
        let schedule = crate::graph::compile_schedule_for_test(&song, 48_000).expect("compile");
        let p = &schedule.track_programs[0];
        let ends = p.ops.iter().filter_map(|op| match op {
            ChainOp::ChainEnd { snapshot_post_fx, snapshot_post_fader, .. } => Some((*snapshot_post_fx, *snapshot_post_fader)),
            _ => None,
        });
        assert_eq!(ends.collect::<Vec<_>>(), [(true, false), (false, true)]);
        assert_eq!((p.snapshot_pre_fx, p.snapshot_post_fx), (false, false));
    }
}
