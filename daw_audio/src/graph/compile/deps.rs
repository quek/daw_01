//! 配線トポロジと、描く順。
//!
//! [`Topology`] は track id → index / 親参照の検査 / group の子・send・パラアウトの入力表 / 役割 / 区間の順を 1 回だけ
//! 組み、op の emit ([`super::wires`]) が読む。循環は `GraphError::Cycle` で弾く。トラック単位の辺の定義は
//! `common::routing_deps::TrackDeps` が唯一の実装で、GUI の配線ガード (Structural) と engine (Active) が同じ辺を数える
//! (`docs/plan_rack_native_devices.md` §5.9)。

use std::collections::{HashMap, HashSet};

use common::model::{Device, PluginInstance, SendMode, Song, TapSource, Track};
use common::protocol::RenderScope;
use common::routing_deps::{DepGraph, EdgeScope, TrackDeps, aux_consumer};

use super::{GraphError, master_chain};
use crate::graph::program::TrackRole;
use crate::graph::program_build::{for_each_played, scoped_devices};
use crate::graph::schedule::{MASTER_OWNER, SoloTables};

/// 描画の区間 (`docs/plan_parallel_graph.md` §1): トラック (song-track index) を、ほかの音が合流する所で分けたもの。
/// 楽器兼 group は両方、leaf は頭だけ、バスは後ろだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    /// 自分の音 (クリップ / ノート) から始まる。
    Head(usize),
    /// 合流した音から始まる。
    Tail(usize),
}

impl Section {
    pub(super) fn track(self) -> usize {
        let (Self::Head(i) | Self::Tail(i)) = self;
        i
    }

    /// 依存 graph の node 番号。
    fn node(self) -> usize {
        match self {
            Self::Head(i) => 2 * i,
            Self::Tail(i) => 2 * i + 1,
        }
    }

    fn of_node(node: usize) -> Self {
        if node.is_multiple_of(2) { Self::Head(node / 2) } else { Self::Tail(node / 2) }
    }
}

/// パラアウトの配線 1 本。
#[derive(Debug, Clone, Copy)]
pub(super) struct Paraout {
    /// plugin の持ち主 (song-track index か [`MASTER_OWNER`])。
    pub(super) owner: u32,
    pub(super) device_id: u64,
    pub(super) port: u8,
}

/// `compile_schedule` の各段が共有する配線の表 (song-track index は `song.tracks` の並び)。
///
/// r.md #131: **いま実行しないトラック** (`Song::executable_mask` = 実効的に無効か、host への読み込み中の plugin を
/// 持つ) はグラフに居ない。以下「無効」はこの意味。
/// 音が流れる表 (`id_to_idx` / `children_of` / `incoming_sends` / `incoming_paraout`) は有効な
/// トラック同士の辺だけを持つので、無効トラックの scratch を読む op は 1 つも出ない (合流 / send /
/// パラアウト / サイドチェイン / follower の tap)。役割 (`roles`) は配線の **構造** で決める — 子を全部無効にした group も
/// group のままで、自分のクリップを leaf として鳴らし始めたりしない。
pub(super) struct Topology {
    /// **有効な** `Track::id` → song-track index。id 0 (未採番) と無効トラックは載せない
    /// (send / パラアウトの解決はここを引く = 無効トラックは dangling と同じ扱い)。
    id_to_idx: HashMap<u32, u32>,
    /// group track id → **有効な**子の song-track index (song 順)。
    pub(super) children_of: HashMap<u32, Vec<u32>>,
    /// dest track id → (source track index, stable `Send::id`, tap mode)。source / dest とも有効な辺だけ。
    /// v29: positional send index は schedule に焼き込まない — engine は `send_id` で live lookup する。
    pub(super) incoming_sends: HashMap<u32, Vec<(u32, u32, SendMode)>>,
    /// dest track id → 鳴っている plugin の aux 出力 (`docs/plan_paraout.md`)。バイパス中の plugin は載らない
    /// (`buffer_aux_out` には最後に鳴らした音が残っている)。
    pub(super) incoming_paraout: HashMap<u32, Vec<Paraout>>,
    /// song-track index → 役割と、頭の区間が持つ top-level device の数 (`[..n]` = 頭、残り = 後ろ)。
    pub(super) roles: Vec<(TrackRole, usize)>,
    /// 描く順の区間。前の区間が作る音は、後ろの区間が同じブロックで読める。
    pub(super) order: Vec<Section>,
}

/// plugin のパラアウトの配線 `(port, dest track id)`。engine が埋める port の数 (`MAX_AUX_OUT`) まで。
fn paraout_routes(p: &PluginInstance) -> impl Iterator<Item = (u8, u32)> + '_ {
    let routes = p.aux_outputs.iter().take(common::process_data::MAX_AUX_OUT);
    (0u8..).zip(routes).filter_map(|(port, route)| Some((port, route.as_ref()?.dest_track)))
}

/// 各トラックの役割と、頭の区間が持つ top-level device の数。
///
/// 子 / send / パラアウトの入力を持つトラックはバス: 合流した音に device 列を掛ける (Ableton の return と同じ)。自分の
/// device がパラアウトを出す group ([`Track::paraout_split_device`]) だけは、楽器の段を合流の前に鳴らす — 子が読む
/// aux 出力を作るのは、その楽器なので。
fn roles(song: &Song, enabled: &[bool]) -> Vec<(TrackRole, usize)> {
    let groups: HashSet<u32> = song.tracks.iter().filter_map(|t| t.parent_group_id).collect();
    let sends = song.tracks.iter().flat_map(|t| &t.sends).map(|s| s.dest_track_id);
    let paraouts = song.all_plugins().flat_map(paraout_routes).map(|(_, dest)| dest);
    let joined: HashSet<u32> = sends.chain(paraouts).collect();
    let role = |(t, &on): (&Track, &bool)| {
        let group = groups.contains(&t.id);
        match t.paraout_split_device().filter(|_| group) {
            _ if !on => (TrackRole::Disabled, 0),
            Some(split) => (TrackRole::GroupWithInstrument, split as usize),
            None if group || (t.id != 0 && joined.contains(&t.id)) => (TrackRole::Bus, 0),
            None => (TrackRole::Leaf, t.devices.len()),
        }
    };
    song.tracks.iter().zip(enabled).map(role).collect()
}

impl Topology {
    /// 存在しない track を親に指す track があれば `DanglingReference`、配線が循環していれば `Cycle`。
    /// `enabled` = `song.executable_mask(..)`。
    pub(super) fn build(song: &Song, enabled: Vec<bool>, scope: RenderScope) -> Result<Self, GraphError> {
        // ---- 親参照の検査。Any existing track can act as a parent — the "group" role is implicit ----
        let ids: HashSet<u32> = song.tracks.iter().map(|t| t.id).filter(|&id| id != 0).collect();
        if let Some(pid) = song.tracks.iter().filter_map(|t| t.parent_group_id).find(|pid| !ids.contains(pid)) {
            return Err(GraphError::DanglingReference(pid));
        }
        // 辺の定義と 3 色 DFS は `TrackDeps` (処理しうる consumer と、有効なトラックの辺だけ)。children 辺が親の循環を、
        // サイドチェイン辺がフィードバック (A → B → A) を、send 辺が send のループを覆う。
        TrackDeps::build(song, EdgeScope::Active).dependency_order().map_err(|_| GraphError::Cycle)?;

        let live = || song.tracks.iter().enumerate().filter(|&(i, _)| enabled[i]);
        let id_to_idx: HashMap<u32, u32> =
            live().filter(|(_, t)| t.id != 0).map(|(i, t)| (t.id, i as u32)).collect();
        let mut children_of: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut incoming_sends: HashMap<u32, Vec<(u32, u32, SendMode)>> = HashMap::new();
        for (i, t) in live() {
            if let Some(pid) = t.parent_group_id {
                children_of.entry(pid).or_default().push(i as u32);
            }
            // 居ない宛先への send は落とす (tolerant, like dangling sidechain)。
            for send in t.sends.iter().filter(|s| id_to_idx.contains_key(&s.dest_track_id)) {
                incoming_sends.entry(send.dest_track_id).or_default().push((i as u32, send.id, send.mode));
            }
        }
        let roles = roles(song, &enabled);
        let mut topo = Self {
            id_to_idx,
            children_of,
            incoming_sends,
            incoming_paraout: HashMap::new(),
            roles,
            order: Vec::new(),
        };
        topo.order = topo.arrange(song, scope)?;
        Ok(topo)
    }

    /// トラック `i` をいま実行するか (`Song::executable_mask`)。
    pub(super) fn enabled(&self, i: usize) -> bool {
        self.roles[i].0 != TrackRole::Disabled
    }

    /// トラック `id` へ合流するトラック (子 → 送り元の順)。パラアウトは plugin から直に流れるので含まない。
    pub(super) fn flows_into(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        let children = self.children_of.get(&id).into_iter().flatten().copied();
        children.chain(self.incoming_sends.get(&id).into_iter().flatten().map(|&(src, ..)| src))
    }

    /// トラック `i` の最後の区間 (ここを通るとトラックの出口の音ができる)。
    fn last(&self, i: u32) -> Section {
        let i = i as usize;
        if self.has(Section::Tail(i)) { Section::Tail(i) } else { Section::Head(i) }
    }

    /// 区間を持つか。
    fn has(&self, s: Section) -> bool {
        match (s, self.roles[s.track()].0) {
            (_, TrackRole::GroupWithInstrument) => true,
            (Section::Head(_), role) => role == TrackRole::Leaf,
            (Section::Tail(_), role) => role == TrackRole::Bus,
        }
    }

    /// 描く順を決める。
    ///
    /// 子の合流と send は必ず前の区間から読む。パラアウトとサイドチェインも前から読めるように並べるが、配線が循環して
    /// いて並べられない辺は落とす (パラアウトを優先する — 鳴らす音そのものなので)。落とした配線は、後ろの区間の
    /// 1 ブロック前の音を読む (`wires`)。
    fn arrange(&mut self, song: &Song, scope: RenderScope) -> Result<Vec<Section>, GraphError> {
        let mut graph = DepGraph::new(2 * song.tracks.len());
        for (i, t) in song.tracks.iter().enumerate().filter(|&(i, _)| self.enabled(i)) {
            let tail = Section::Tail(i).node();
            if self.roles[i].0 == TrackRole::GroupWithInstrument {
                graph.add(tail, Section::Head(i).node());
            }
            for from in self.flows_into(t.id) {
                graph.add(tail, self.last(from).node());
            }
        }
        let edges = self.device_edges(song, scope);
        let mut all = graph.clone();
        for (to, from) in &edges {
            all.add(to.node(), from.node());
        }
        let order = all.order().or_else(|_| {
            for (to, from) in &edges {
                if !graph.would_cycle(to.node(), from.node()) {
                    graph.add(to.node(), from.node());
                }
            }
            graph.order()
        });
        let order = order.map_err(|_| GraphError::Cycle)?;
        Ok(order.into_iter().map(Section::of_node).filter(|&s| self.has(s)).collect())
    }

    /// 鳴らす device の配線を辿ってパラアウトの表 (`incoming_paraout`) を埋め、トラックを跨ぐ辺 `(受ける区間, 出す区間)` を
    /// パラアウト → サイドチェインの順に返す。master の chain は必ず最後に描くので、出す側にも受ける側にも数えない。
    fn device_edges(&mut self, song: &Song, scope: RenderScope) -> Vec<(Section, Section)> {
        // 鳴らす device / chain の id → 居る区間。
        let mut homes: HashMap<u64, Section> = HashMap::new();
        let mut plugins: Vec<(u32, &PluginInstance)> = Vec::new();
        let mut taps: Vec<(Section, TapSource)> = Vec::new();
        for (i, t) in song.tracks.iter().enumerate().filter(|&(i, _)| self.enabled(i)) {
            for (at, (d, scope)) in scoped_devices(&t.devices, scope).enumerate() {
                let section = if at < self.roles[i].1 { Section::Head(i) } else { Section::Tail(i) };
                for_each_played(d, scope, &mut |d| {
                    homes.insert(d.id(), section);
                    match d {
                        Device::Plugin(p) => plugins.push((i as u32, p)),
                        Device::Parallel(r) => homes.extend(r.chains.iter().map(|c| (c.id, section))),
                        Device::Native(_) => {}
                    }
                    let consumer = aux_consumer(d, &t.automation_lanes, &t.mod_routings).filter(|c| !c.inactive);
                    let routes = consumer.into_iter().flat_map(|c| c.routes.iter().flatten());
                    taps.extend(routes.map(|r| (section, r.tap.source)));
                });
            }
        }
        for d in master_chain(song, scope) {
            for_each_played(d, scope, &mut |d| {
                if let Device::Plugin(p) = d {
                    plugins.push((MASTER_OWNER, p));
                }
            });
        }
        for (owner, p) in plugins {
            // 居ない / 無効な宛先は落とす。
            for (port, dest) in paraout_routes(p).filter(|(_, dest)| self.id_to_idx.contains_key(dest)) {
                self.incoming_paraout.entry(dest).or_default().push(Paraout { owner, device_id: p.id, port });
            }
        }
        let mut edges: Vec<(Section, Section)> = Vec::new();
        for (i, t) in song.tracks.iter().enumerate() {
            let sources = self.incoming_paraout.get(&t.id).into_iter().flatten();
            edges.extend(sources.filter_map(|p| Some((Section::Tail(i), *homes.get(&p.device_id)?))));
        }
        edges.extend(taps.into_iter().filter_map(|(to, source)| {
            let from = match source {
                TapSource::Track(t) => self.last(*self.id_to_idx.get(&t)?),
                TapSource::Chain(c) => *homes.get(&c)?,
            };
            Some((to, from))
        }));
        edges.retain(|(to, from)| to.track() != from.track());
        edges
    }

    /// solo の透過規則の配線 ([`SoloTables`]): 流れ込む辺は「子 → group」と「send 元 → send 先」(有効 / 無効を
    /// 問わない)、親は `parent_group_id` の track。受け取る側は id で引く (同じ id の track が複数あれば全部が受け取る)。
    /// RT は buffer ごとにこの辺を 1 回辿るだけで、Song の配線を歩かない (`docs/plan_unbounded_tracks.md` §2.3 —
    /// 旧実装は RT で Song の配線を固定長のスタック配列で BFS していて、32 本を超えると判定が壊れた)。
    pub(super) fn solo_tables(&self, song: &Song) -> SoloTables {
        let flows = song.tracks.iter().enumerate().flat_map(|(to, t)| self.flows_into(t.id).map(move |from| (from, to as u32)));
        let parent = song.tracks.iter().map(|t| t.parent_group_id.and_then(|pid| self.id_to_idx.get(&pid).copied())).collect();
        SoloTables::build(flows, parent, (0..song.tracks.len()).map(|i| self.enabled(i)).collect())
    }
}
