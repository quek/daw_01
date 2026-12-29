//! 実物のプラグインや機器を使う検査。プラグインの側の不具合で落ちうるので、ほかの検査と分けてある。
//!
//! 商用の VST3 と Launchpad は `#[ignore]` (VST3 は `make test-real-vst3`)。LV2 は dev shell が渡すので、いつも回る。

#[allow(dead_code)] // `launch` と共用
#[path = "../support/script.rs"]
mod script;
#[allow(dead_code)] // `launch` と共用
#[path = "../support/wav.rs"]
mod wav;

mod vst3;

mod lv2_real;
mod pdc_real_vst3;
mod plugin_dirty_real_vst3;
mod real_launchpad;
mod sidechain_real_vst3;
