//! CLAP `audio-ports` 拡張への問い合わせ (main / aux の channel 数)。`clap_plugin.rs` から機械的に切り出した
//! (サイズ budget = 不変条件 9)。

use std::ffi::{c_char, c_void};

use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORTS_RESCAN_NAMES, CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_host_audio_ports, clap_plugin_audio_ports,
};
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;

use crate::clap_host::Host;
use crate::process_scaffold::AudioPorts;

/// `clap_plugin::get_extension`。
pub(crate) type GetExtFn = unsafe extern "C" fn(*const clap_plugin, *const c_char) -> *const c_void;

/// ホストの側の `clap.audio-ports`。
pub(crate) const HOST_AUDIO_PORTS: clap_host_audio_ports =
    clap_host_audio_ports { is_rescan_flag_supported: Some(rescans), rescan: Some(rescan) };

unsafe extern "C" fn rescans(_host: *const clap_host, _flag: u32) -> bool {
    true
}

/// 口は activate のたびに数え直す ([`query_audio_ports`]) ので、止まっている間の知らせにすることは無い。変えてよいのは
/// 止まっている間だけだが、動いている間に言う plugin は動かし直す。
unsafe extern "C" fn rescan(host: *const clap_host, flags: u32) {
    if flags & !CLAP_AUDIO_PORTS_RESCAN_NAMES != 0 {
        unsafe { Host::restart_if_active(host) };
    }
}

/// いま宣言している音の口 ([main-thread])。
pub(crate) fn query_audio_ports(plugin: *const clap_plugin, get_ext: GetExtFn) -> AudioPorts {
    AudioPorts {
        input: query_port_channel_count(plugin, get_ext, true),
        output: query_port_channel_count(plugin, get_ext, false),
        aux_in: query_extra_port_channels(plugin, get_ext, true),
        aux_out: query_extra_port_channels(plugin, get_ext, false),
    }
}

/// 先頭 (= main として扱う port 0) より後ろの全 port の channel 数を、宣言順で返す。
///
/// **件数も channel 数も切り詰めない**: `clap_process.audio_inputs` / `audio_outputs` は
/// `clap_plugin_audio_ports->count()` と同じ個数で、添字が `get()` に対応しなければならない
/// (`clap/process.h`)。減らすと、個数を見ない plugin が範囲外を読む。host が配線できる数
/// (`MAX_AUX_IN` / `MAX_AUX_OUT`) を超えた入力は無音、出力は捨てる。
fn query_extra_port_channels(
    plugin: *const clap_plugin,
    get_ext: GetExtFn,
    is_input: bool,
) -> Vec<u32> {
    let ext_ptr =
        unsafe { get_ext(plugin, CLAP_EXT_AUDIO_PORTS.as_ptr()) } as *const clap_plugin_audio_ports;
    if ext_ptr.is_null() {
        return Vec::new();
    }
    let ext = unsafe { &*ext_ptr };
    let (Some(count_fn), Some(get)) = (ext.count, ext.get) else {
        return Vec::new();
    };
    let port_count = unsafe { count_fn(plugin, is_input) };
    (1..port_count)
        .map(|i| {
            let mut info = std::mem::MaybeUninit::<clap_audio_port_info>::zeroed();
            // 取れない port も飛ばさない (以降の添字がずれる)。
            if unsafe { get(plugin, i, is_input, info.as_mut_ptr()) } {
                unsafe { info.assume_init() }.channel_count
            } else {
                0
            }
        })
        .collect()
}

/// Queries the plugin's first audio port in the given direction. Returns `0`
/// when the plugin declares no port of that direction.
fn query_port_channel_count(
    plugin: *const clap_plugin,
    get_ext: GetExtFn,
    is_input: bool,
) -> u32 {
    let ext_ptr =
        unsafe { get_ext(plugin, CLAP_EXT_AUDIO_PORTS.as_ptr()) } as *const clap_plugin_audio_ports;
    if ext_ptr.is_null() {
        // Extension missing entirely — assume stereo output, no input.
        return if is_input { 0 } else { 2 };
    }
    let ext = unsafe { &*ext_ptr };
    let count_fn = match ext.count {
        Some(f) => f,
        None => return if is_input { 0 } else { 2 },
    };
    let port_count = unsafe { count_fn(plugin, is_input) };
    if port_count == 0 {
        return 0;
    }
    let Some(get) = ext.get else {
        return if is_input { 0 } else { 2 };
    };
    let mut info = std::mem::MaybeUninit::<clap_audio_port_info>::zeroed();
    let ok = unsafe { get(plugin, 0, is_input, info.as_mut_ptr()) };
    if !ok {
        return if is_input { 0 } else { 2 };
    }
    unsafe { info.assume_init() }.channel_count
}

#[cfg(test)]
mod tests {
    use super::*;

    /// VCV Rack と同じ形: 入力 8 port。5 番目だけ `get` に失敗し、最後は 4ch。
    unsafe extern "C" fn count(_: *const clap_plugin, _: bool) -> u32 {
        8
    }
    unsafe extern "C" fn get(_: *const clap_plugin, i: u32, _: bool, info: *mut clap_audio_port_info) -> bool {
        unsafe { (*info).channel_count = if i == 7 { 4 } else { 2 } };
        i != 5
    }
    static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(count), get: Some(get) };
    unsafe extern "C" fn get_ext(_: *const clap_plugin, _: *const c_char) -> *const c_void {
        std::ptr::from_ref(&PORTS).cast()
    }

    #[test]
    fn every_declared_port_after_the_first_is_kept_in_order() {
        let ports = query_extra_port_channels(std::ptr::null(), get_ext, true);
        assert_eq!(ports, [2, 2, 2, 2, 0, 2, 4]);
        assert!(ports.len() > common::process_data::MAX_AUX_IN);
    }
}
