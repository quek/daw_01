//! 遅れのある所のつまみの線と、再生の状態の記録 ([`LateValues`]) を作る。区間を全部組み、信号の位置が決まった後に走る。
//!
//! **規則は 1 つ**: つまみの値は、そのつまみが効く所を流れる音の位置まで遅らせる。例外は次の 2 つ。
//! - 曲全体のもの (テンポ・拍子・移調) と、変調そのもの (ソースのつまみ・深さ) は遅らせない。変調の値と深さは、行き先の
//!   つまみの分だけ遅れて届く。
//! - envelope follower の値は、聴いている音の位置だけもう遅れているので、その分を引く。聴いている音の方が遅ければ引ききれない
//!   (先の音は聴けない) ので、差の分だけ遅れて効く。follower が深さを動かすときも同じ。follower が別のソースのつまみを動かす
//!   ときは引けない (そのソースの値に混ざった後なので、行き先のつまみの分だけ余計に遅れる)。

use std::collections::HashMap;

use common::model::{AudioTap, AutomationTarget, Song, TapPoint, TapSource, TrackBuiltinParam};
use common::song_index::ParamSubject;

use super::wires::Wires;
use crate::graph::late_transport::LateTransport;
use crate::graph::late_values::{Flow, LateValues, SourceTrait, lane_moves};
use crate::graph::program::{ChainProgram, TrackRole};

impl Wires<'_> {
    /// `target` のつまみが効く所の、`flow` の位置。遅らせないつまみと、いま鳴らしていない所のつまみは 0。`out` = 持ち主の出口。
    fn knob_at(&self, target: &AutomationTarget, flow: Flow, out: u32) -> u32 {
        use TrackBuiltinParam as B;
        if flow == Flow::Notes {
            // ノートの行き先を決めるのは Selector だけ。
            let AutomationTarget::TrackBuiltin(B::ParallelSelect { parallel_id }) = *target else { return 0 };
            return self.knobs.get(&ParamSubject::Parallel(parallel_id)).and_then(|at| at.notes).unwrap_or(0);
        }
        let knob = |subject| self.knobs.get(&subject).map(|at| at.audio);
        let at = match *target {
            AutomationTarget::TrackBuiltin(ref param) => match *param {
                B::Volume | B::Pan => Some(out),
                B::ChainGain { chain_id } | B::ChainPan { chain_id } => {
                    self.placed.get(&AudioTap::new(TapSource::Chain(chain_id), TapPoint::PostFader)).map(|&(_, at)| at)
                }
                B::ParallelSplitFreq { parallel_id, .. } | B::ParallelSelect { parallel_id } => {
                    knob(ParamSubject::Parallel(parallel_id))
                }
                // 出力の音量は、Mix で混ぜる所と同じ出口に掛かる。
                B::ParallelOutGain { parallel_id: id } | B::DeviceMix { device_id: id } => knob(ParamSubject::DeviceMix(id)),
                // 送りは自分の線を持つ (`Wires::send_gain`)。
                B::Mute | B::SendGain { .. } => None,
            },
            AutomationTarget::PluginParam { device_id, .. } | AutomationTarget::NativeParam { device_id, .. } => {
                self.devices.get(&device_id).copied()
            }
            AutomationTarget::MasterLimiter(_) => Some(out),
            AutomationTarget::SongTempo
            | AutomationTarget::SongTimeSigNumerator
            | AutomationTarget::SongTranspose
            | AutomationTarget::ModSourceParam { .. }
            | AutomationTarget::ModRoutingDepth { .. }
            | AutomationTarget::ImageBuiltin(_)
            | AutomationTarget::TextBuiltin(_)
            | AutomationTarget::GroupTransform(_) => None,
        };
        at.unwrap_or(0)
    }

    /// 送り元 `track_idx` の送り `send_id` のカーブの線 (`Schedule::send_gains`)。遅れが無いか、動かないなら `None`。
    pub(super) fn send_gain(&mut self, track_idx: u32, send_id: u32) -> Option<u32> {
        let (track, at) = (&self.song.tracks[track_idx as usize], self.tracks[track_idx as usize]);
        let lag = |t: &AutomationTarget, flow| {
            if flow == Flow::Audio && ParamSubject::of(t) == ParamSubject::Send(send_id) { at } else { 0 }
        };
        let late = LateValues::build(&track.automation_lanes, &[], lag, |_| SourceTrait::default(), |_| None);
        (!late.is_empty()).then(|| {
            self.send_gains.push(late);
            self.send_gain_keys.push((track.id, send_id));
            self.send_gains.len() as u32 - 1
        })
    }

    /// 全部の program に線を置く。`master` = master の chain を通った後の位置。
    pub(super) fn late_values(&self, programs: &mut [ChainProgram], master_program: &mut ChainProgram, master: u32) {
        let song = self.song;
        let sources: HashMap<u32, SourceTrait> = (song.mod_sources.iter().filter(|m| song.mod_source_active(m)))
            .map(|m| {
                let heard = m.follower().and_then(|(tap, _)| self.placed.get(tap?)).map_or(0, |&(_, at)| at);
                (m.id, SourceTrait { lag: heard, per_note: m.kind.is_per_note() })
            })
            .collect();
        let depth_lags = depth_lags(song, &sources);
        let build = |lanes, routings, out| {
            let source = |id| sources.get(&id).copied().unwrap_or_default();
            LateValues::build(lanes, routings, |t, flow| self.knob_at(t, flow, out), source, |id| depth_lags.get(&id).copied())
        };
        for ((program, track), &out) in programs.iter_mut().zip(&song.tracks).zip(&self.tracks) {
            if program.role != TrackRole::Disabled {
                program.late = build(&track.automation_lanes, &track.mod_routings, out);
                program.late.transport = LateTransport::new(program.transport_reach());
            }
        }
        master_program.late = build(&song.song_lanes, &song.song_mod_routings, master);
        master_program.late.transport = LateTransport::new(master_program.transport_reach());
    }
}

/// 深さが動く配線と、それを動かすものがもう遅れている量。何本かで動かすなら、一番遅れていないものに合わせる (1 本の値に
/// 混ざった後なので、別々には遅らせられない)。
fn depth_lags(song: &Song, sources: &HashMap<u32, SourceTrait>) -> HashMap<u32, u32> {
    let lanes = song.tracks.iter().flat_map(|t| &t.automation_lanes).chain(&song.song_lanes).filter(|l| lane_moves(l));
    let routings = song.all_mod_routings().filter(|r| r.enabled);
    let moved = routings.filter_map(|r| Some((&r.target, sources.get(&r.source_id)?.lag)));
    let movers = lanes.map(|l| (&l.target, 0)).chain(moved);
    let mut lags = HashMap::new();
    for (target, lag) in movers {
        if let AutomationTarget::ModRoutingDepth { routing_id } = *target {
            lags.entry(routing_id).and_modify(|l: &mut u32| *l = lag.min(*l)).or_insert(lag);
        }
    }
    lags
}
