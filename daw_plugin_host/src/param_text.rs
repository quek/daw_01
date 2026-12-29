//! param の値と文字の行き来。CLAP `value_to_text` / `text_to_value`、VST3 `getParamStringByValue` /
//! `getParamValueByString`、LV2 の `scalePoint` と単位 ([`crate::lv2`])。どれも plugin-main thread。

use std::ffi::CString;

use clap_sys::ext::params::clap_plugin_params;
use clap_sys::plugin::clap_plugin;
use common::protocol::{DeviceAddr, PluginEvent};
use vst3::ComPtr;
use vst3::Steinberg::Vst::{IEditController, IEditControllerTrait, String128};
use vst3::Steinberg::kResultOk;

use crate::PluginHost;
use crate::vst3_scan::utf16_buf_to_string;

/// これより長い文字は値の表示とみなさない (欄にも入らない)。
const MAX_CHARS: usize = 64;

impl PluginHost {
    /// 聞かれた値の全部に答える ([`crate::owed`] から。固まっている間は待たせる)。
    pub(crate) fn tell_param_texts(&self, device: DeviceAddr, values: Vec<(u32, f64)>) {
        let Some(rec) = self.instances.get(&device) else { return };
        let texts = values.into_iter().map(|(id, value)| (id, value, rec.plugin.param_text(id, value).and_then(readable)));
        self.emit(PluginEvent::PluginParamTexts { device, texts: texts.collect() });
    }

    /// 固まっていて聞けなければ、読めなかったと答える。
    pub(crate) fn read_param_text(&self, device: DeviceAddr, request: u64, param_id: u32, text: &str) {
        let Some(rec) = self.instances.get(&device) else { return };
        let reachable = rec.plugin.audio_half().watch().settle_or_give_up();
        let value = reachable.then(|| rec.plugin.param_from_text(param_id, text.trim())).flatten().filter(|v| v.is_finite());
        self.emit(PluginEvent::PluginParamTextRead { device, request, value });
    }
}

/// 画面に出せる文字だけを通す。
fn readable(text: String) -> Option<String> {
    let text = text.trim();
    let broken = |c: char| c.is_control() || c == char::REPLACEMENT_CHARACTER;
    (!text.is_empty() && text.chars().count() <= MAX_CHARS && !text.chars().any(broken)).then(|| text.to_owned())
}

/// 値の文字に単位を足す。値の文字が単位まで含んでいれば足さない (JUCE 製は、両方に書くものがある)。
pub(crate) fn with_unit(text: &str, unit: &str) -> String {
    let (text, unit) = (text.trim(), unit.trim());
    if text.is_empty() || unit.is_empty() || text.ends_with(unit) { text.to_owned() } else { format!("{text} {unit}") }
}

/// [`with_unit`] の逆。単位の前が数字か空白のときだけ外す ("2.3 kHz" から "Hz" を外さない)。
pub(crate) fn without_unit<'a>(text: &'a str, unit: &str) -> &'a str {
    let (text, unit) = (text.trim(), unit.trim());
    let Some(cut) = text.len().checked_sub(unit.len()).filter(|&at| !unit.is_empty() && text.is_char_boundary(at)) else {
        return text;
    };
    let (number, tail) = text.split_at(cut);
    let splits = number.ends_with(|c: char| c.is_whitespace() || c.is_ascii_digit() || c == '.');
    if splits && tail.eq_ignore_ascii_case(unit) { number.trim_end() } else { text }
}

pub(crate) fn clap_text(plugin: *const clap_plugin, params: Option<*const clap_plugin_params>, id: u32, value: f64) -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `params` は plugin の extension (load 時に null を除いてある)。渡す長さは buf の長さ。
    let write = unsafe { &*params? }.value_to_text?;
    if !unsafe { write(plugin, id, value, buf.as_mut_ptr().cast(), buf.len() as u32) } {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

pub(crate) fn clap_value(plugin: *const clap_plugin, params: Option<*const clap_plugin_params>, id: u32, text: &str) -> Option<f64> {
    let text = CString::new(text).ok()?;
    let mut value = 0.0;
    // SAFETY: 同上。`text` は NUL で終わり、呼び出しの間生きている。
    let read = unsafe { &*params? }.text_to_value?;
    unsafe { read(plugin, id, text.as_ptr(), &raw mut value) }.then_some(value)
}

pub(crate) fn vst3_text(controller: &ComPtr<IEditController>, id: u32, value: f64) -> Option<String> {
    let mut buf: String128 = [0; 128];
    let ok = unsafe { controller.getParamStringByValue(id, value, &raw mut buf) } == kResultOk;
    ok.then(|| utf16_buf_to_string(&buf))
}

pub(crate) fn vst3_value(controller: &ComPtr<IEditController>, id: u32, text: &str) -> Option<f64> {
    let mut buf: String128 = [0; 128];
    // 最後の 1 つは NUL に残す。
    for (to, from) in buf[..127].iter_mut().zip(text.encode_utf16()) {
        *to = from;
    }
    let mut value = 0.0;
    let ok = unsafe { controller.getParamValueByString(id, buf.as_mut_ptr(), &raw mut value) } == kResultOk;
    ok.then_some(value)
}
