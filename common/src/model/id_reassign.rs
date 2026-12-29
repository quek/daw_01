//! 未採番 (`0`) と重複した安定 id の採り直し。読み込みで id を正す口 (`Song::ensure_ids` ほか) が全部ここを通す。
//!
//! 重複したら **先に出た方が id を持ち続け**、後の方に新しい id を振る。id で引く口は先頭を返すので、外からの参照は
//! 今まで指していた方に残る。後の方の中からの参照 (自分のトラックのレーンや変調) は、[`Reassigned`] で付いていく。
//!
//! wire に載らないロジックだけを持つ (`common/build.rs` の `WIRE_SOURCES` 対象外)。

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use super::ids::{IdNum, take_next_id};
use super::*;

/// 1 つの id 空間の採り直し。
pub(super) struct Reassign<T> {
    next: T,
    seen: HashSet<T>,
}

impl<T: IdNum + Hash> Reassign<T> {
    /// `used` = 空間にある id の全部 (`0` と重複を含む)。新しい id はどれよりも上から振る。途中までの最大で振ると、
    /// 後ろに居る本物の id とぶつかり、そちらが重複として振り直される。
    pub fn new(counter: T, used: impl Iterator<Item = T>) -> Self {
        let above = used.max().map_or(T::FIRST, T::succ);
        Self { next: counter.max(above).max(T::FIRST), seen: HashSet::new() }
    }

    /// 走査の順に全部の id へ当てる。
    pub fn settle(&mut self, id: &mut T) {
        if *id < T::FIRST || !self.seen.insert(*id) {
            *id = take_next_id(&mut self.next);
            self.seen.insert(*id);
        }
    }

    /// 走査を終えた後の counter。
    pub fn counter(self) -> T {
        self.next
    }
}

/// 並びの全部を採り直す。`used` と `items` は同じ並びを 2 回渡す。
pub(super) fn reassign<'a, T: IdNum + Hash + 'a>(
    counter: &mut T,
    used: impl Iterator<Item = T>,
    items: impl Iterator<Item = &'a mut T>,
) {
    let mut ids = Reassign::new(*counter, used);
    items.for_each(|id| ids.settle(id));
    *counter = ids.counter();
}

/// 1 つの持ち主 (トラック / master) の中での、元の id → 今の id。同じ持ち主の中で重複していたら、先の方。
#[derive(Default)]
struct Reassigned<T>(HashMap<T, T>);

impl<T: IdNum + Hash> Reassigned<T> {
    fn settle(&mut self, ids: &mut Reassign<T>, id: &mut T) {
        let old = *id;
        ids.settle(id);
        if old >= T::FIRST {
            self.0.entry(old).or_insert(*id);
        }
    }
}

/// `devices` の中どうしの参照 (Selector が選んでいる chain、chain から取るサイドチェイン) を `ids` で付け替える。
pub(super) fn retarget_within(devices: &mut [Device], ids: &HashMap<u64, u64>) {
    for_each_parallel_mut(devices, &mut |r| {
        if let Split::Selector { active_chain, .. } = &mut r.split
            && let Some(&new) = ids.get(active_chain)
        {
            *active_chain = new;
        }
    });
    retarget_chain_taps(devices, |chain| ids.get(&chain).copied());
}

/// 置き場 1 つのレーンと変調の、id で束縛する宛先 (`AutomationTarget::bound_node_id_mut` が種類の SSoT) を `ids` で付け替える。
pub fn retarget_bound_nodes(lanes: &mut [AutomationLane], routings: &mut [ModRouting], ids: &HashMap<u64, u64>) {
    for target in targets_mut(lanes, routings) {
        if let Some(id) = target.bound_node_id_mut()
            && let Some(&new) = ids.get(id)
        {
            *id = new;
        }
    }
}

fn targets_mut<'a>(
    lanes: &'a mut [AutomationLane],
    routings: &'a mut [ModRouting],
) -> impl Iterator<Item = &'a mut AutomationTarget> {
    lanes.iter_mut().map(|l| &mut l.target).chain(routings.iter_mut().map(|r| &mut r.target))
}

impl Song {
    /// device / chain / Parallel の id を採り直す。空間は曲に 1 つ (同じ id が 2 つあると、plugin host が 2 つを 1 つの実体に
    /// まとめる)。
    pub(super) fn reassign_device_ids(&mut self) {
        let mut used = Vec::new();
        for devices in self.tracks.iter().map(|t| &t.devices).chain([&self.master_fx_chain]) {
            for_each_node_id(devices, &mut |id| used.push(id));
        }
        let mut ids = Reassign::new(self.ids.next_device_id, used.into_iter());
        let tracks = self.tracks.iter_mut().map(|t| (&mut t.devices, &mut t.automation_lanes, &mut t.mod_routings));
        let master = (&mut self.master_fx_chain, &mut self.song_lanes, &mut self.song_mod_routings);
        for (devices, lanes, routings) in tracks.chain([master]) {
            let mut moved = Reassigned::default();
            for_each_node_id_mut(devices, &mut |id| moved.settle(&mut ids, id));
            retarget_within(devices, &moved.0);
            retarget_bound_nodes(lanes, routings, &moved.0);
        }
        self.ids.next_device_id = ids.counter();
    }

    /// 変調の id を採り直す。空間は曲に 1 つ (`ModRoutingDepth` が 1 本を指すため)。
    pub(super) fn reassign_mod_routing_ids(&mut self) {
        let mut ids = Reassign::new(self.ids.next_mod_routing_id, self.all_mod_routings().map(|r| r.id));
        let tracks = self.tracks.iter_mut().map(|t| (&mut t.automation_lanes, &mut t.mod_routings));
        for (lanes, routings) in tracks.chain([(&mut self.song_lanes, &mut self.song_mod_routings)]) {
            let mut moved = Reassigned::default();
            routings.iter_mut().for_each(|r| moved.settle(&mut ids, &mut r.id));
            for target in targets_mut(lanes, routings) {
                if let AutomationTarget::ModRoutingDepth { routing_id } = target
                    && let Some(&new) = moved.0.get(routing_id)
                {
                    *routing_id = new;
                }
            }
        }
        self.ids.next_mod_routing_id = ids.counter();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_format::PluginFormat;

    fn plugin(id: u64) -> Device {
        Device::Plugin(PluginInstance { id, ..PluginInstance::new("test.fx".into(), PluginFormat::Clap) })
    }
    fn param(device_id: u64) -> AutomationTarget {
        AutomationTarget::PluginParam { device_id, param_id: 3, legacy_device_index: None }
    }
    fn depth(id: u32, routing_id: u32) -> ModRouting {
        routing(id, AutomationTarget::ModRoutingDepth { routing_id })
    }
    fn routing(id: u32, target: AutomationTarget) -> ModRouting {
        ModRouting { id, source_id: 1, target, depth: 0.5, polarity: Polarity::default(), enabled: true }
    }

    /// トラックを丸ごと写したファイル (トラック・device・変調の id が全部重なる) を開く。1 本目は何も変わらず、外からの参照は
    /// 1 本目に残る。2 本目は新しい id になり、自分の device と変調を指すレーンと変調は、自分の物に付いていく。
    #[test]
    fn トラックの写しは独立したトラックになり中の参照も付いていく() {
        let copied = Track {
            id: 5,
            devices: vec![plugin(7)],
            automation_lanes: vec![AutomationLane { id: 1, ..AutomationLane::new(param(7), 0.0) }],
            mod_routings: vec![routing(1, param(7)), depth(2, 1)],
            next_lane_id: 2,
            ..Track::default()
        };
        let mut child = Track { id: 6, parent_group_id: Some(5), ..Track::default() };
        child.sends.push(Send { id: 1, dest_track_id: 5, gain: 1.0, mode: SendMode::default(), enabled: true });
        let mut song = Song {
            tracks: vec![copied.clone(), copied.clone(), child.clone()],
            mod_sources: vec![ModSource {
                id: 1,
                owner_track_id: 5,
                color: [0.0; 3],
                enabled: true,
                kind: ModSourceKind::Lfo(LfoConfig::default()),
            }],
            ..Song::default()
        };
        song.normalize_after_load().expect("id");

        let [first, second, third] = &song.tracks[..] else { panic!("3 本") };
        let nodes = |t: &Track| {
            let mut ids = Vec::new();
            for_each_node_id(&t.devices, &mut |id| ids.push(id));
            ids
        };
        assert_eq!((first.id, first.devices[0].id(), &first.automation_lanes[0].target), (5, 7, &param(7)));
        assert!(![0, 5, 6].contains(&second.id) && song.ids.next_track_id > second.id.max(6));
        assert_eq!((third.parent_group_id, third.sends[0].dest_track_id), (Some(5), 5));
        assert_eq!(song.mod_sources[0].owner_track_id, 5);

        assert!(nodes(second).iter().all(|id| !nodes(first).contains(id)));
        let own = second.devices.iter().find(|d| matches!(d, Device::Plugin(_))).expect("写しの plugin").id();
        assert_eq!(second.automation_lanes.iter().map(|l| l.target.clone()).collect::<Vec<_>>(), [param(own)]);
        let [to_plugin, to_depth] = &second.mod_routings[..] else { panic!("変調 2 本") };
        assert_eq!(to_plugin.target, param(own));
        assert_eq!(to_depth.target, AutomationTarget::ModRoutingDepth { routing_id: to_plugin.id });
        assert!(to_plugin.id > 2, "変調の id も分かれる");

        let settled = song.clone();
        song.normalize_after_load().expect("id");
        assert_eq!(song, settled, "開き直しても変わらない");
    }

    /// 未採番の後ろに、counter より先の id を持つ本物が居る (`ensure_ids` だけを通す script の経路)。
    #[test]
    fn 未採番に振る番号は後ろに居る本物とぶつからない() {
        let mut song = Song { tracks: vec![Track::default(), Track { id: 1, ..Track::default() }], ..Song::default() };
        song.ids.next_track_id = 1;
        song.tracks[0].id = 0;
        song.ensure_ids();
        assert_eq!(song.tracks.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 1]);
    }
}
