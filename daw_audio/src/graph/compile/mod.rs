//! Schedule compiler: `Song` → `Schedule`.
//!
//! 配線の編集 (トラックの追加 / 削除・group の付け替え・send・プラグインの遅れの報告 …) のたびに off-RT で走り、
//! できた `Schedule` を RT スレッドが次の buffer で差し替える。
//!
//! 段の分担 ([`compile_schedule`] はこの順に呼んで `Schedule` を組み立てるだけ):
//! - [`deps`] — 配線トポロジ (group の子 / send・パラアウトの入力 / 役割) と、トラックを区間に分けて並べる描く順
//!   (循環は `GraphError::Cycle`)。
//! - [`wires`] — 描く順に区間を組む: 合流と鍵の op、信号の位置と、それを揃える遅延。device 列の展開は
//!   `graph::program_build`。
//! - [`knobs`] — 遅れのある所のつまみの値を、そこを流れる音に揃える線。
//! - [`tail`] — (書き出し用) つながりに沿って足した響きの長さ。
//! - [`emit`] — 音を作らない op (envelope follower / 可視化の tap) を末尾に積む。

mod deps;
mod emit;
mod knobs;
pub(super) mod tail;
#[cfg(test)]
mod tests;
pub(super) mod wires;

use std::collections::{HashMap, HashSet};

use common::model::{MASTER_TRACK_ID, Song, limiter_lookahead_samples};
use common::protocol::RenderScope;

use super::program::{ChainOp, ChainProgram, NoteInput, TrackRole};
use common::model::{plugin_in_scope, scoped_devices};
use super::render_graph::RenderGraph;
use super::schedule::{BufRef, MASTER_OWNER, NodeOp, Schedule, TapLatency};
use deps::Topology;
use wires::Wires;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    /// Routing graph contains a cycle (`parent_group_id` chain, send loop,
    /// or sidechain feedback).
    Cycle,
    /// A `parent_group_id` / send dest / sidechain source references a
    /// track id that doesn't exist in the song, or names a track of the
    /// wrong kind (e.g. `parent_group_id` pointing at an Audio track).
    DanglingReference(u32),
}

/// 安定 `device_id` → プラグインが報告した processing latency (samples) と、曲の位置から自分で音を作るか。
///
/// r.md #9: 報告値は plugin host が持つ **実行時の観測値** であって曲の中身ではない
/// ので `Song` には載せない (載せると保存され、開き直したときに host の報告と
/// 食い違って「開いただけで `*`」 になる)。 engine は
/// `AudioCommand::SetDeviceLatency` でこの表を更新し、 信号の位置は [`wires`] が device ごとに
/// 数える (GUI 側では集計しない)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceLatencies(HashMap<u64, LatencyReport>);

/// device 1 つの報告。既定値は報告が無いのと同じ。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LatencyReport {
    samples: u32,
    from_song: bool,
}

impl DeviceLatencies {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `device_id` の遅れ (報告が無ければ 0)。
    #[must_use]
    pub fn of(&self, device_id: u64) -> u32 {
        self.get(device_id).samples
    }

    /// `device_id` は、届く音やノートではなく、曲の位置から自分で音を作るか (VOICEVOX / ARA)。
    #[must_use]
    pub fn plays_from_song(&self, device_id: u64) -> bool {
        self.get(device_id).from_song
    }

    fn get(&self, device_id: u64) -> LatencyReport {
        self.0.get(&device_id).copied().unwrap_or_default()
    }

    /// 報告 1 つ。
    pub fn report(&mut self, device_id: u64, samples: u32, from_song: bool) {
        let report = LatencyReport { samples, from_song };
        if report == LatencyReport::default() {
            self.0.remove(&device_id);
        } else {
            self.0.insert(device_id, report);
        }
    }
}

#[cfg(test)]
impl FromIterator<(u64, u32)> for DeviceLatencies {
    fn from_iter<I: IntoIterator<Item = (u64, u32)>>(reports: I) -> Self {
        let mut all = Self::new();
        reports.into_iter().for_each(|(id, samples)| all.report(id, samples, false));
        all
    }
}

#[cfg(test)]
impl<const N: usize> From<[(u64, u32); N]> for DeviceLatencies {
    fn from(reports: [(u64, u32); N]) -> Self {
        reports.into_iter().collect()
    }
}

/// r.md #131: host への読み込みがまだ確定していない安定 `device_id` の集合 (`AudioCommand::SetLoadingDevices`)。
///
/// [`DeviceLatencies`] と同じく `Song` に載らない実行時の状態で、所有者は daw_gui の `pending_plugin_loads`。
/// compile はこれを鳴らすトラック (と group の子孫) をグラフに入れない ([`executable_tracks`])。
pub type LoadingDevices = HashSet<u64>;

/// r.md #131: song-track index 順に、`scope` の描画でいま実行するトラック (`Song::executable_mask`)。
///
/// 待たせるのは **読み込み中で、かつこの描画で op を出す plugin** だけ (`plugin_in_scope` — op と latency の会計と
/// 同じ規則): bypass 中の plugin や、素材だけを描く scope (`RenderScope::Sources`) の FX は読み込みを待っても
/// 鳴り方が変わらないので待たない。compile と、live の組み直しの要否 (`SetLoadingDevices`) が同じここを引く。
#[must_use]
pub fn executable_tracks(song: &Song, loading_devices: &LoadingDevices, scope: RenderScope) -> Vec<bool> {
    let held: HashSet<u64> = (song.tracks.iter())
        .flat_map(|t| scoped_devices(&t.devices, scope))
        .flat_map(|(d, scope)| common::model::plugins(std::slice::from_ref(d)).map(move |p| (p, scope)))
        .filter(|&(p, scope)| loading_devices.contains(&p.id) && plugin_in_scope(p, scope))
        .map(|(p, _)| p.id)
        .collect();
    song.executable_mask(|p| held.contains(&p.id))
}

/// Compile a `Schedule` from `song`.
///
/// この compile は `Vec` / `HashMap` の heap 確保を伴うが、 **off-RT で実行される**:
/// 呼び出し元は `main.rs` の publish 経路 (receive スレッド) と `export.rs`
/// のみ。 RT パス (audio callback) は wait-free SPSC (`rtrb`) 経由に
/// pre-compiled な `RtBundle` を pop して swap-in するだけで、 この alloc は
/// RT から完全に消えている (`ProjectRt::install_bundle` 参照)。
///
/// `scope` = どの処理段を通すか (live / 書き出しは `RenderScope::Mix`)。通さない段は program の形で表す
/// (device の op を出さない / Parallel の混ぜ方 / `ChainProgram::fader` / `Schedule::master_stage`) ので、
/// 描く関数 (`render_master_buffer`) は scope に依らず 1 本。
///
/// `loading_devices` = host への読み込み中の device (r.md #131)。live publish と書き出しは同じ表を渡す
/// (`device_latencies` と同じく compile の入力は live / export 共通)。
pub fn compile_schedule(
    song: &Song,
    device_latencies: &DeviceLatencies,
    loading_devices: &LoadingDevices,
    sample_rate: u32,
    scope: RenderScope,
) -> Result<Schedule, GraphError> {
    // r.md #131: いま実行しないトラック (実効的に無効 / 読み込み中の plugin を鳴らす) はグラフに居ない
    // (手も op も出さない)。鳴っていたノートを戻ったときに離せるよう、ノートの受け口だけは持つ (`VoiceTable::set_away`)。
    let topo = Topology::build(song, executable_tracks(song, loading_devices, scope), scope)?;
    let empty = |track_id: u32, role: TrackRole| {
        let mut program = ChainProgram::empty(track_id);
        (program.role, program.fader) = (role, scope.fader());
        program
    };
    let mut programs: Vec<ChainProgram> =
        song.tracks.iter().zip(&topo.roles).map(|(t, &(role, _))| empty(t.id, role)).collect();
    for (program, track) in programs.iter_mut().zip(&song.tracks).filter(|(p, _)| p.role == TrackRole::Disabled) {
        let hears = common::model::plugins(&track.devices).filter(|p| p.ports.has_note_input);
        program.note_inputs.extend(hears.map(|p| NoteInput::new(p.id, false, None)));
    }
    let mut master_program = empty(MASTER_TRACK_ID, TrackRole::Leaf);

    let mut wires = Wires::new(song, &topo, scope, device_latencies, sample_rate);
    for &section in &topo.order {
        wires.section(section, &mut programs[section.track()]);
    }
    let (mix, master) = wires.master(&mut master_program);
    wires.late_values(&mut programs, &mut master_program, master);
    // docs/plan_modulation.md §3/§5: per-`ModSource` envelope follower。
    let (follower_slots, follower_keys) = emit::emit_followers(song, &mut wires);
    emit::emit_scope_taps(song, mix, &mut wires);
    wires.settle(&mut programs, &mut master_program);
    let Wires { nodes, delay_lines, delay_keys, send_gains, send_gain_keys, tracks, devices, .. } = wires;

    let reads = programs.iter().chain([&master_program]).flat_map(|p| &p.ops).filter_map(ChainOp::tap);
    let read: HashSet<BufRef> = nodes.iter().filter_map(NodeOp::tap).chain(reads).collect();
    for (owner, program) in (0u32..).zip(&mut programs).chain([(MASTER_OWNER, &mut master_program)]) {
        program.finish(owner, &read);
    }
    // r.md #129 §8.3.4: Limiter の先読み遅延は compile 時に焼く (PDC の会計と DSP が同じ値を見る —
    // `Song::master_limiter_latency_active`: 静的 ON または On レーン / 変調、§18-G)。
    let master_limiter_latency = scope.master() && song.master_limiter_latency_active();
    let limiter = if master_limiter_latency { limiter_lookahead_samples(sample_rate) } else { 0 };
    let master_latency_samples = master.saturating_add(limiter);

    let mut schedule = Schedule {
        graph: RenderGraph::build(song.tracks.len(), &nodes),
        // solo の透過規則の表 (「子 / send 元が solo なら bus も透過」と folder solo。RT で配線を歩かない)。
        solo: topo.solo_tables(song),
        nodes,
        delay_lines,
        delay_keys,
        send_gains,
        send_gain_keys,
        follower_hists: follower_slots.iter().map(|_| Default::default()).collect(),
        follower_slots,
        follower_keys,
        track_programs: programs,
        master_program,
        master_midi_a: Vec::with_capacity(crate::mixer::MAX_EVENTS),
        master_midi_b: Vec::with_capacity(crate::mixer::MAX_EVENTS),
        master_latency_samples,
        tap_latency: TapLatency { tracks, devices, master: master_latency_samples },
        master_limiter_latency,
        master_stage: scope.master(),
        state_keys: Default::default(),
        meter_bufs: Vec::new(),
    };
    schedule.index_state_keys();
    schedule.reserve_meter_bufs();
    Ok(schedule)
}

/// 配線が壊れていて [`compile_schedule`] できない曲の代わり: 全トラックを実行しない形 (無音)。鳴っていたノートを、直って
/// 戻ったときに離せるよう、トラックとノートの受け口は残す (空の `Schedule` だとボイス表ごと失う)。
pub fn silent_schedule(
    song: &Song,
    device_latencies: &DeviceLatencies,
    loading_devices: &LoadingDevices,
    sample_rate: u32,
) -> Schedule {
    let mut song = song.clone();
    for track in &mut song.tracks {
        (track.enabled, track.parent_group_id) = (false, None);
    }
    // 無効なトラックは辺を張らないので、居ない親も循環も残らない。
    compile_schedule(&song, device_latencies, loading_devices, sample_rate, RenderScope::Mix)
        .unwrap_or_else(|_| Schedule::empty())
}

/// compile する master の fx chain: scope が master を通さないなら空 (op も latency も出さない)。
fn master_chain(song: &Song, scope: RenderScope) -> &[common::model::Device] {
    if scope.master() { &song.master_fx_chain } else { &[] }
}

/// テスト用: 「どの device も latency を報告していない」 前提で compile する短縮形。
/// PDC を検証するテストだけが `compile_schedule` に表を明示的に渡す。
#[cfg(test)]
pub(crate) fn compile_schedule_for_test(song: &Song, sample_rate: u32) -> Result<Schedule, GraphError> {
    compile_schedule(song, &DeviceLatencies::new(), &LoadingDevices::new(), sample_rate, RenderScope::Mix)
}

/// テスト用: `devices` だけを持つトラック 1 本 (id 1) の曲を compile する (`track_programs[0]` がその program)。
#[cfg(test)]
pub(crate) fn compile_devices_for_test(
    devices: &[common::model::Device],
    latencies: &DeviceLatencies,
    scope: RenderScope,
) -> Schedule {
    let mut track = common::model::Track::default();
    (track.id, track.devices) = (1, devices.to_vec());
    let song = Song { tracks: vec![track], ..Song::default() };
    compile_schedule(&song, latencies, &LoadingDevices::new(), 48_000, scope).expect("compile")
}
