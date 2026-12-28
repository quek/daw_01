//! トラックを跨ぐ配線 — 合流 (子 / パラアウト / send / master) と鍵 (サイドチェイン) — を組む。
//!
//! **揃える規則は 1 つ**: 流れる信号 (音 / ノート / 鍵) はどれも「曲の位置からの遅れ」= 位置 (samples) を持ち、合流する所・
//! 同じ device に届く所では、全員を一番遅いものに揃える。遅延を置くのは読む側の op で、量は必ず
//! 「揃える位置 − 読んだ所の位置」。トラックの中 (device の手前 / 並列の chain / Mix の原音) は `program_build` が同じ規則で
//! 数える。
//!
//! 区間 ([`Section`]) を描く順に組んでいく。組み終えた所の音は位置つきで [`Wires::placed`] に載り、後の区間はそこから
//! 同じブロックの音を読む。まだ載っていない所を読む配線 — 循環しているか、必ず最後に描く master の中を読むもの — は、
//! 前のブロックの音を読む ([`Wires::settle`])。遅れが 1 ブロックに決まらない (ブロックの長さは描くたびに変わる) ので、
//! 位置には数えない。
//!
//! つまみの値 (オートメーション・変調) と、device が見る再生の状態 (位置・テンポ・再生中か) も、効く所を流れる音の位置に
//! 揃える ([`super::knobs`])。曲の位置から自分で音を作る plugin (VOICEVOX / ARA) だけは遅れの無い所で走らせ、出た音の方を
//! 遅らせる。

use std::collections::HashMap;

use common::model::{AudioTap, ChainRef, SendMode, Song, TapPoint, TapSource, after_instrument_index, pre_fx_index};
use common::protocol::RenderScope;
use common::song_index::ParamSubject;

use super::deps::{Section, Topology};
use super::{DeviceLatencies, master_chain};
use crate::graph::delay_line::{Delay, DelayLine};
use crate::graph::late_values::LateValues;
use crate::graph::mix::program_tap_owner;
use crate::graph::native::ScMode;
use crate::graph::program::{ChainProgram, KeyTo, TrackRole};
use crate::graph::program_build::{Builder, Pos};
use crate::graph::schedule::{BufRef, DelayKey, MASTER_OWNER, NodeOp};

/// 読む所をまだ鳴らしていない鍵。
pub(in crate::graph) struct PendingKey {
    pub tap: AudioTap,
    /// 受ける device の持ち主 (song-track index か [`MASTER_OWNER`])。
    pub owner: u32,
    pub to: KeyTo,
}

/// 組みかけの schedule。
pub(in crate::graph) struct Wires<'a> {
    pub(super) song: &'a Song,
    topo: &'a Topology,
    pub scope: RenderScope,
    pub latencies: &'a DeviceLatencies,
    pub sample_rate: u32,
    /// 描く順の op (`Schedule::nodes`)。
    pub nodes: Vec<NodeOp>,
    pub delay_lines: Vec<DelayLine>,
    /// `delay_lines` と平行な鍵。
    pub delay_keys: Vec<DelayKey>,
    /// 鳴らし終えた所 → (音の器, 位置)。
    pub placed: HashMap<AudioTap, (BufRef, u32)>,
    /// `TapLatency::devices`。
    pub devices: HashMap<u64, u32>,
    /// トラックの出口の位置 (song-track index 順)。楽器兼 group は、後ろの区間を組むまで頭の区間の出口。
    pub tracks: Vec<u32>,
    pub pending: Vec<PendingKey>,
    /// `devices` と `placed` に載らないつまみが効く所の位置: 分け方のつまみ (`Parallel`) と、出口で混ぜるつまみ (`DeviceMix`)。
    pub knobs: HashMap<ParamSubject, Pos>,
    /// `Schedule::send_gains` と、平行な鍵。
    pub send_gains: Vec<LateValues>,
    pub send_gain_keys: Vec<(u32, u32)>,
}

impl<'a> Wires<'a> {
    pub(super) fn new(
        song: &'a Song,
        topo: &'a Topology,
        scope: RenderScope,
        latencies: &'a DeviceLatencies,
        sample_rate: u32,
    ) -> Self {
        Self {
            song,
            topo,
            scope,
            latencies,
            sample_rate,
            nodes: Vec::with_capacity(song.tracks.len() * 2 + 1),
            delay_lines: Vec::new(),
            delay_keys: Vec::new(),
            placed: HashMap::new(),
            devices: HashMap::new(),
            tracks: vec![0; song.tracks.len()],
            pending: Vec::new(),
            knobs: HashMap::new(),
            send_gains: Vec::new(),
            send_gain_keys: Vec::new(),
        }
    }

    pub fn delay(&mut self, key: DelayKey, frames: u32) -> Option<Delay> {
        Delay::alloc(&mut self.delay_lines, &mut self.delay_keys, key, frames)
    }

    /// もう鳴らした plugin の出力の位置 (パラアウトも同じ)。
    fn output(&self, device_id: u64) -> Option<u32> {
        let input = *self.devices.get(&device_id)?;
        Some(input.saturating_add(self.latencies.of(device_id)))
    }

    /// `source` の `tap_point` の音が `src` に載った (位置 `at`)。
    pub fn place(&mut self, source: TapSource, tap_point: TapPoint, src: BufRef, at: u32) {
        self.placed.insert(AudioTap::new(source, tap_point), (src, at));
    }

    /// トラックの区間 1 つを組む。`program` はそのトラックのもの (楽器兼 group は 2 つの区間を同じ program に続けて積む)。
    pub(super) fn section(&mut self, section: Section, program: &mut ChainProgram) {
        let i = section.track();
        let (track, owner) = (&self.song.tracks[i], i as u32);
        let devices = track.devices.as_slice();
        let (role, split) = self.topo.roles[i];
        let group_with_instrument = role == TrackRole::GroupWithInstrument;
        // 楽器の main を子へ出すと、合流で自分の音は捨てる (残すのは子の和だけ)。
        let main_to_child = group_with_instrument && track.paraout_main_to_child();
        let (range, at, pre_fx) = match section {
            Section::Head(_) => {
                (0..split, Pos { audio: 0, notes: Some(0) }, (!group_with_instrument).then(|| pre_fx_index(devices)))
            }
            Section::Tail(_) => {
                let own = (group_with_instrument && !main_to_child).then(|| self.tracks[i]);
                (split..devices.len(), Pos { audio: self.join(i, own), notes: None }, Some(split))
            }
        };
        // 焼いた楽器の音を足す点。捨てる自分の音に足しても消えるので、main を子へ出すなら合流の後。純粋なバスは
        // クリップを鳴らさない。
        let after_instrument = after_instrument_index(devices)
            .map(|k| if main_to_child { k.max(split) } else { k })
            .filter(|&k| {
                let in_head = k < split || (k == split && !main_to_child);
                role != TrackRole::Bus && in_head == matches!(section, Section::Head(_))
            });
        let stores = (track.automation_lanes.as_slice(), track.mod_routings.as_slice());
        let mut b = Builder::new(program, self, owner, stores);
        let out = b.section(devices, range, after_instrument, pre_fx, at);
        let pre_fx = b.own_pre_fx;
        self.tracks[i] = out.audio;
        self.nodes.push(match section {
            Section::Head(_) => {
                program.head_end = program.ops.len();
                NodeOp::ProcessTrack { track_idx: owner }
            }
            Section::Tail(_) => NodeOp::ProcessGroupFx { track_idx: owner },
        });
        // Pre-FX の点を持つ区間を通れば、トラックの出口まで来ている。
        if let Some(pre_fx) = pre_fx.filter(|_| track.id != 0) {
            let source = TapSource::Track(track.id);
            self.place(source, TapPoint::PreFx, BufRef::PreFxScratch(owner), pre_fx);
            self.place(source, TapPoint::PostFx, BufRef::PreFaderScratch(owner), out.audio);
            self.place(source, TapPoint::PostFader, BufRef::TrackScratch(owner), out.audio);
        }
    }

    /// バス `i` の合流: 子の出口・パラアウト・send を、一番遅いものに揃えて足す。`own` = 楽器兼 group が合流の後も残す自分の音の
    /// 位置。戻り値 = 合流した音の位置。
    fn join(&mut self, i: usize, own: Option<u32>) -> u32 {
        let (topo, track) = (self.topo, &self.song.tracks[i]);
        let children = topo.children_of.get(&track.id).map_or(&[][..], Vec::as_slice);
        let paraouts = topo.incoming_paraout.get(&track.id).map_or(&[][..], Vec::as_slice);
        let sends = topo.incoming_sends.get(&track.id).map_or(&[][..], Vec::as_slice);
        let tracks = topo.flows_into(track.id).map(|t| self.tracks[t as usize]);
        let outputs = paraouts.iter().filter_map(|p| self.output(p.device_id));
        let at = tracks.chain(outputs).chain(own).max().unwrap_or(0);

        let (srcs, dst) = (self.sources(children, at), i as u32);
        let mix = match own {
            Some(own) => {
                let own = self.delay(DelayKey::MixDst { track_id: track.id }, at - own);
                NodeOp::MixAdditive { srcs, dst, own }
            }
            None => NodeOp::Mix { srcs, dst: BufRef::TrackScratch(dst) },
        };
        self.nodes.push(mix);
        for p in paraouts {
            // まだ鳴らしていない plugin なら、器に残っている前のブロックの音をそのまま読む。
            let frames = self.output(p.device_id).map_or(0, |from| at - from);
            let delay = self.delay(DelayKey::ParallelOut { device_id: p.device_id, port: p.port }, frames);
            self.nodes.push(NodeOp::ParallelOutTap {
                owner: p.owner,
                device_id: p.device_id,
                port: p.port,
                dst_track: dst,
                delay,
            });
        }
        // The gain is applied live by the engine (`MixSend`), not baked here.
        for &(src_track_idx, send_id, mode) in sends {
            let track_id = self.song.tracks[src_track_idx as usize].id;
            let delay = self.delay(DelayKey::Send { track_id, send_id }, at - self.tracks[src_track_idx as usize]);
            let gain = self.send_gain(src_track_idx, send_id);
            self.nodes.push(NodeOp::MixSend { src_track_idx, mode, dst, send_id, delay, gain });
        }
        at
    }

    /// 合流するトラック `srcs` と、位置 `at` に揃える遅延。
    fn sources(&mut self, srcs: &[u32], at: u32) -> Vec<(u32, Option<Delay>)> {
        let source = |&i: &u32| {
            let (track_id, from) = (self.song.tracks[i as usize].id, self.tracks[i as usize]);
            (i, self.delay(DelayKey::MixSrc { track_id }, at - from))
        };
        srcs.iter().map(source).collect()
    }

    /// 最上位のトラックを master へ合流し、master の chain を組む。戻り値 = (合流した音の位置, chain を通った後の位置)。
    pub(super) fn master(&mut self, program: &mut ChainProgram) -> (u32, u32) {
        let song = self.song;
        let top = song.tracks.iter().enumerate().filter(|&(i, t)| self.topo.enabled(i) && t.parent_group_id.is_none());
        let top: Vec<u32> = top.map(|(i, _)| i as u32).collect();
        let mix = top.iter().map(|&i| self.tracks[i as usize]).max().unwrap_or(0);
        let srcs = self.sources(&top, mix);
        self.nodes.push(NodeOp::Mix { srcs, dst: BufRef::Master });
        let devices = master_chain(song, self.scope);
        let stores = (song.song_lanes.as_slice(), song.song_mod_routings.as_slice());
        let at = Pos { audio: mix, notes: None };
        let out = Builder::new(program, self, MASTER_OWNER, stores).section(devices, 0..devices.len(), None, None, at);
        (mix, out.audio)
    }

    /// 組んだときにまだ鳴らしていなかった所を読む鍵を、前のブロックの音を読む op にする (全部の区間を組んだ後)。
    ///
    /// 置く所は読む器で決まる。トラックの出口はブロックごとに別の器なので、末尾で読んで次のブロックの device へ届ける。
    /// program の中の器はブロックを跨いで残るので、鳴らす前 (先頭) に読む — master の chain は `nodes` の後に鳴るので、末尾で
    /// 読むと 2 ブロック前の音になる。
    pub(super) fn settle(&mut self, programs: &mut [ChainProgram], master: &mut ChainProgram) {
        let mut first = Vec::new();
        for PendingKey { tap, owner, to } in std::mem::take(&mut self.pending) {
            let program = if owner == MASTER_OWNER { &mut *master } else { &mut programs[owner as usize] };
            if let Some(&(src, _)) = self.placed.get(&tap) {
                program.expect_key(to);
                let read = if program_tap_owner(src).is_some() { &mut first } else { &mut self.nodes };
                read.push(NodeOp::Key { src, owner, to, delay: None });
            } else if let KeyTo::Native { slot } = to
                && self.source_disabled(&tap)
            {
                program.natives[slot as usize].sc_mode = ScMode::Silent;
            }
        }
        self.nodes.splice(0..0, first);
    }

    /// r.md #131: tap の読み元が **実効的に無効なトラック** (かその中の chain) か。鳴らさない読み元のうち、これは
    /// dangling (Song に居ない) や bypass 中と違って「無音の読み元」(内蔵 device は無音で検出する。plugin の port は
    /// どれでも inactive = 無音)。
    fn source_disabled(&self, tap: &AudioTap) -> bool {
        let owner = match tap.source {
            TapSource::Track(t) => Some(t),
            TapSource::Chain(c) => self.song.chain_owner_track(ChainRef::Chain(c)),
        };
        owner.and_then(|t| self.song.track_index_by_id(t)).is_some_and(|i| !self.topo.enabled(i))
    }
}
