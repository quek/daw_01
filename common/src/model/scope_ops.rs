//! 描く段 ([`RenderScope`]) が、トラックのどの device を鳴らすか。engine の compile (op を出す device) と、daw_gui の
//! 焼き込み (焼く前に初期化する plugin) が同じ規則を引く。

use super::*;
use crate::protocol::RenderScope;

/// plugin の op を出すか: bypass 中は出さない。`scope` がトラックの fx を通さない (`RenderScope::Sources`) なら、
/// 音声入力を持つ device (= 入ってくる音を加工する) も出さない — 音源 (音声入力を持たない device) は残す。
/// トラックの device に効く scope は [`scoped_devices`] で引く。
/// r.md #131: 読み込み中の plugin がトラックを待たせるかもこれを引く (`daw_audio::graph::compile::executable_tracks`)。
#[must_use]
pub fn plugin_in_scope(p: &PluginInstance, scope: RenderScope) -> bool {
    !p.bypassed && (scope.track_fx() || !p.ports.has_audio_input)
}

/// トラックの top-level の `devices` と、それぞれに効く scope。`RenderScope::Sources::through_instrument` は頭から
/// 主役の楽器までを With FX と同じに (混ぜも内蔵 device も) 通すので、そこだけ `PostFx`。
pub fn scoped_devices(devices: &[Device], scope: RenderScope) -> impl Iterator<Item = (&Device, RenderScope)> {
    let through = match scope {
        RenderScope::Sources { through_instrument: true } => after_instrument_index(devices).unwrap_or(0),
        _ => 0,
    };
    devices.iter().enumerate().map(move |(i, d)| (d, if i < through { RenderScope::PostFx } else { scope }))
}

/// `d` を鳴らすか (op を出すか)。
/// - 内蔵 device は bypass 中でも出す (実効 ON/OFF は RT が block 頭で解決し、切り替えは crossfade)。未採番 (id 0) は
///   引き当てられないので出さない。どれも入ってくる音を加工するので、トラックの fx を通さない scope では出さない。
/// - chain を全部消した Parallel は Live / Bitwig と同じく素通し (何も無いのと同じ)。
#[must_use]
pub fn is_played(d: &Device, scope: RenderScope) -> bool {
    match d {
        Device::Plugin(p) => plugin_in_scope(p, scope),
        Device::Native(nd) => nd.id != 0 && scope.track_fx(),
        Device::Parallel(r) => !r.bypassed && !r.chains.is_empty(),
    }
}

/// `d` と、その中の鳴らす device を信号順に `f` へ渡す (engine の compile が op を出すものと同じ)。
pub fn for_each_played<'a>(d: &'a Device, scope: RenderScope, f: &mut impl FnMut(&'a Device)) {
    if !is_played(d, scope) {
        return;
    }
    f(d);
    if let Device::Parallel(r) = d {
        r.chains.iter().flat_map(|c| &c.devices).for_each(|d| for_each_played(d, scope, f));
    }
}

/// `devices` (トラックのチェーン) を `scope` で描くときに鳴らす plugin の id。
#[must_use]
pub fn played_plugin_ids(devices: &[Device], scope: RenderScope) -> Vec<u64> {
    let mut ids = Vec::new();
    for (d, scope) in scoped_devices(devices, scope) {
        for_each_played(d, scope, &mut |d| {
            if let Device::Plugin(p) = d {
                ids.push(p.id);
            }
        });
    }
    ids
}
