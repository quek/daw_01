//! 音を作らない op — envelope follower と、可視化 device が映す音の tap — を schedule の末尾に積む。
//! どちらも全部の音が確定した後に読むだけなので、順番や循環の制約は無い。

use common::model::{AudioTap, Song, TapPoint, TapSource, Track};

use super::wires::Wires;
use crate::graph::follower::FollowerSlot;
use crate::graph::schedule::{BufRef, NodeOp};

/// docs/plan_modulation.md §3/§5: per-`ModSource` envelope follower.
/// Coefficients are baked here (recompile-time) so the RT path never
/// derives them (§10)。
///
/// `slot` は **schedule の内部 index** で、`follower_slots` / `follower_keys` の 2 本が
/// 同じ並び。外へ出る値 (GUI へ publish する面 / sidecar) は
/// `follower_keys[slot]` = `ModSource::id` を組にして運ぶ
/// (`crate::mod_tick::eval_plane`、アーキ不変条件 1)。envelope follower の slot は
/// EnvelopeFollow node が `env` を駆動するが、generator (LFO/Random/MSEG/Steps) の
/// slot は inert で、engine が `common::modulators::generator_scalar` を刻みの
/// song 位置から評価して載せる。
pub(super) fn emit_followers(song: &Song, wires: &mut Wires<'_>) -> (Vec<FollowerSlot>, Vec<u32>) {
    let mut follower_slots: Vec<FollowerSlot> = Vec::new();
    let mut follower_keys: Vec<u32> = Vec::new();
    for (slot, ms) in song.mod_sources.iter().enumerate() {
        match &ms.kind {
            common::model::ModSourceKind::EnvelopeFollower { tap, follower } => {
                follower_slots.push(FollowerSlot::from_config(follower, wires.sample_rate));
                // docs/plan_modulation.md §6: tap_point で source buffer を解決。入力なし (`None`) /
                // 読み元が居ない (dangling / r.md #131 無効トラック) / 評価されない source (バイパス中・無効
                // トラックに帰属) は follower node を emit しない。
                let src = tap.as_ref().filter(|_| song.mod_source_active(ms)).and_then(|tap| wires.placed.get(tap));
                match src {
                    Some(&(src, _)) => {
                        wires.nodes.push(NodeOp::EnvelopeFollow { src, slot: slot as u32 });
                        // §5 D: 状態移送キー = ModSource の安定 id (0 = 未採番、移送対象外)。
                        follower_keys.push(ms.id);
                    }
                    // 進まない slot は **鍵を持たない** (0 = 状態を移送せず、plan の slot とも組まない)。
                    // 鍵を残すと前の schedule の envelope を引き継いだまま誰も進めず、`env_at_tick` が
                    // 最後の値を返し続ける = 読み元を失った変調が固まる (「変調なし」にならない)。
                    None => follower_keys.push(0),
                }
            }
            // generator: inert slot (env 未使用、 generator_scalar が値を供給)。
            _ => {
                follower_keys.push(ms.id);
                follower_slots.push(FollowerSlot::from_config(&common::model::FollowerConfig::default(), wires.sample_rate));
            }
        }
    }
    (follower_slots, follower_keys)
}

/// `docs/plan_daw_screen_mv.md` P4: 可視化 device ごとに `ScopeTap` を末尾に積む。映す音は device を置いた
/// トラックの post-fader、「Master を映す」(param 0 の値。自動化は見ない) なら master のバス (master の映像効果は音を通さない
/// ので master fx の前の和。位置 `mix`)。映らない device は積まない (`active_visualizers`)。
/// 読み元の音の遅れを `Wires::devices` に device id で足す。
pub(super) fn emit_scope_taps(song: &Song, mix: u32, wires: &mut Wires<'_>) {
    for track in &song.tracks {
        let out = AudioTap::new(TapSource::Track(track.id), TapPoint::PostFader);
        for (inst, _) in common::video_fx::active_visualizers(song, track) {
            let tap = if watches_master(track, inst) { Some((BufRef::Master, mix)) } else { wires.placed.get(&out).copied() };
            if let Some((src, at)) = tap {
                wires.nodes.push(NodeOp::ScopeTap { src, device_id: inst.id });
                wires.devices.insert(inst.id, at);
            }
        }
    }
}

/// 可視化 device の「Master を映す」が on か (自動化のカーブは見ない)。
fn watches_master(track: &Track, inst: &common::model::PluginInstance) -> bool {
    common::video_fx::def_by_id(&inst.plugin_id)
        .and_then(|def| def.param(common::video_fx::vis_param::MASTER))
        .is_some_and(|p| common::video_fx::param_base(inst, p, &track.automation_lanes) >= 0.5)
}
