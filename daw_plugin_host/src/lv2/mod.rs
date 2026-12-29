//! LV2 プラグインのホスト。
//!
//! RDF (TTL) の読み込み・DSO の読み込み・状態の直列化は lilv に任せ (jalv / Ardour / Carla と同じ)、ホストの
//! feature (URID map / options / log …) と `run` の周りは自分で持つ。
//!
//! - [`world`] — lilv の world (プロセスに 1 つ、`crate::module_cache::ModuleCache` が持つ) と URID map。
//! - [`ports`] — TTL のポート構成と daw_01 の音の口 / param との対応。
//! - [`param_ids`] — param の番号とポートの対応。
//! - [`features`] — プラグインへ渡す feature。
//! - [`audio`] / [`plugin`] — split-half の audio half / main half (`crate::plugin_instance`)。
//! - [`state`] — state の save / restore の成否。
//! - [`worker`] — `worker:schedule` (重い仕事を非 RT のスレッドへ)。
//! - [`time`] — transport (`time:Position`)。
//! - [`ui`] — プラグインの UI (`ui:X11UI`) をエディタ窓に埋め込む。
//! - [`patch`] — property で出る param (`patch:writable`)。
//! - [`packet`] — 可変長のメッセージの SPSC ring (worker / UI ⇄ DSP)。
//! - [`scan`] — `--scan-plugins` の LV2 の行。
//!
//! 一次情報: LV2 1.18 の spec (header と TTL、nixpkgs `lv2`)、lilv 0.28 の `lilv.h`、jalv (参照ホスト)。

mod audio;
mod features;
mod ffi;
mod param_ids;
mod patch;
mod plugin;
mod ports;
mod packet;
pub mod scan;
mod state;
mod time;
mod ui;
mod value_text;
mod worker;
mod world;

#[cfg(test)]
mod patch_tests;
#[cfg(test)]
mod port_groups_tests;
#[cfg(test)]
mod tests;

pub use plugin::Lv2Plugin;
pub use world::Lv2World;
