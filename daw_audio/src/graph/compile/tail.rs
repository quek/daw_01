//! 曲が終わった後、つながりに沿って響きがどれだけ続くか。書き出しと焼き込みが、無音をどこまで待つかを決める
//! (`crate::export_tail`)。
//!
//! 直列は足し、並列と合流は長い方を取る。サイドチェインの鍵は音として流れないので数えない。

use std::collections::HashMap;

use common::model::{Device, Song, is_played, scoped_devices};
use common::protocol::{RenderScope, TailLength};

use super::deps::{Section, Topology};
use super::{GraphError, LoadingDevices, executable_tracks, master_chain};
use crate::graph::schedule::MASTER_OWNER;

/// 安定 `device_id` → プラグインが答えた響きの長さ。答えの無い物は載せない。
pub type DeviceTails = HashMap<u64, TailLength>;

/// 響きの長さ。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ring {
    /// 分かっている分の和 (サンプル)。終わらない物は `u64::MAX`。
    pub frames: u64,
    /// 長さを答えない device を通る。
    pub unknown: bool,
}

impl Ring {
    /// 続けて通る。
    fn then(self, next: Self) -> Self {
        Self { frames: self.frames.saturating_add(next.frames), unknown: self.unknown || next.unknown }
    }

    /// 並べて混ぜる。
    fn or(self, other: Self) -> Self {
        Self { frames: self.frames.max(other.frames), unknown: self.unknown || other.unknown }
    }
}

impl From<TailLength> for Ring {
    fn from(tail: TailLength) -> Self {
        match tail {
            TailLength::Unknown => Self { frames: 0, unknown: true },
            TailLength::Frames(frames) => Self { frames: frames.into(), unknown: false },
            TailLength::Endless => Self { frames: u64::MAX, unknown: false },
        }
    }
}

/// `song` を `scope` で描いた音の響き。`natives` = 内蔵 device の id → 響きの長さ (載っていなければ 0)。
pub fn song_ring(
    song: &Song,
    tails: &DeviceTails,
    natives: &HashMap<u64, u64>,
    loading_devices: &LoadingDevices,
    scope: RenderScope,
) -> Result<Ring, GraphError> {
    let topo = Topology::build(song, executable_tracks(song, loading_devices, scope), scope)?;
    let chain = Chain { tails, natives };
    let mut tracks = vec![Ring::default(); song.tracks.len()];
    for &section in &topo.order {
        let i = section.track();
        let track = &song.tracks[i];
        let split = topo.roles[i].1;
        let mut devices = scoped_devices(&track.devices, scope);
        tracks[i] = match section {
            Section::Head(_) => chain.through(Ring::default(), devices.by_ref().take(split)),
            Section::Tail(_) => {
                // 楽器兼 group の自分の音は、頭の区間が `tracks[i]` に置いてある。
                let paraouts = topo.incoming_paraout.get(&track.id).into_iter().flatten();
                let owners = paraouts.map(|p| p.owner).filter(|&owner| owner != MASTER_OWNER);
                let joined = topo.flows_into(track.id).chain(owners).map(|t| tracks[t as usize]);
                chain.through(joined.fold(tracks[i], Ring::or), devices.skip(split))
            }
        };
    }
    let top = song.tracks.iter().zip(&tracks).filter(|(t, _)| t.parent_group_id.is_none());
    let mix = top.map(|(_, ring)| *ring).fold(Ring::default(), Ring::or);
    Ok(chain.through(mix, master_chain(song, scope).iter().map(|d| (d, scope))))
}

struct Chain<'a> {
    tails: &'a DeviceTails,
    natives: &'a HashMap<u64, u64>,
}

impl Chain<'_> {
    /// `from` の音が `devices` を順に通った後の響き。
    fn through<'d>(&self, from: Ring, devices: impl Iterator<Item = (&'d Device, RenderScope)>) -> Ring {
        devices.filter(|&(d, scope)| is_played(d, scope)).fold(from, |ring, (d, scope)| ring.then(self.device(d, scope)))
    }

    fn device(&self, d: &Device, scope: RenderScope) -> Ring {
        match d {
            Device::Plugin(p) => self.tails.get(&p.id).copied().unwrap_or_default().into(),
            Device::Native(nd) => Ring { frames: self.natives.get(&nd.id).copied().unwrap_or(0), unknown: false },
            Device::Parallel(r) => {
                let chains = r.chains.iter().map(|c| self.through(Ring::default(), c.devices.iter().map(|d| (d, scope))));
                chains.fold(Ring::default(), Ring::or)
            }
        }
    }
}
