//! Routing graph for the audio engine.
//!
//! [`Schedule`] is an immutable, RT-safe execution plan compiled from the
//! current `Song` (`compile`), delivered to the CPAL audio thread inside an
//! `RtBundle` (wait-free SPSC ring) and driven per buffer by `execute`
//! (`render_master_buffer` — live と offline export の共通経路)。
//! plugin の addressing は安定 device id (`PluginInstance::id`) 一本
//! (`docs/plan_arch_refactor.md` §1/§5)。

// bin crate なので「外部 API 面」は無く、 再 export の一部 (GraphError /
// DelayKey / FollowerSlot 等) は module 内テスト経由でしか名指しされない —
// unused-import 警告を抑止して re-export 面を安定に保つ。
#![allow(unused_imports)]

pub mod band_split;
pub mod bypass;
mod compile;
mod delay_line;
pub mod execute;
pub mod follower;
/// r.md #156: デバイス入力をトラックのチェーン入口へ流す受け皿。
pub mod input_stage;
/// 遅れのある所の、曲の位置と再生の状態。
pub mod late_transport;
/// 遅れのある所のつまみの値の線。
pub mod late_values;
mod mix;
pub mod native;
mod note_delay;
pub mod notes;
pub mod profile;
pub mod program;
mod program_build;
pub mod render_graph;
pub mod schedule;
pub mod selector_split;
pub mod step;
pub mod voices;

pub use compile::tail::{DeviceTails, Ring, song_ring};
pub use compile::{DeviceLatencies, GraphError, LoadingDevices, compile_schedule, executable_tracks, silent_schedule};
#[cfg(test)]
pub(crate) use compile::{compile_devices_for_test, compile_schedule_for_test};
pub use delay_line::DelayLine;
#[cfg(test)]
pub use execute::execute_schedule_post_dispatch;
pub use execute::{process_master_fx_chain, process_track_owned, render_master_buffer, prepare_block, set_pd_transport};
pub use follower::{FollowerHist, FollowerSlot};
pub use late_values::{LateValues, ValuePlane};
pub use native::{DeviceScopeTap, NativeIo, ScopeSink};
pub use profile::GraphProfile;
pub use program::{ChainOp, ChainProgram, ProgramCtx, run_chain_program};
pub use schedule::{BufRef, DelayKey, NodeOp, Schedule, TapLatency};
