//! plugin host が `PluginParamList` で送ってくる param 表の、プロジェクトごとのキャッシュ
//! ([`super::ProjectIpc::plugin_params`])。
//!
//! 表が変わるたびに進む世代 ([`PluginParamTable::generation`]) を持つ。レーン名のように param 表から作る派生を
//! 世代キャッシュに載せるため (r.md #129)。書き換えはこの型のメソッドだけ (field は private) なので、世代の
//! 進め忘れは起きない。param id → 位置の索引も一緒に持ち、1 param を引くたびに表を線形探索しない
//! (1 プラグインで数万 param の実例がある)。

use std::cell::RefCell;
use std::collections::HashMap;

use common::protocol::PluginParamInfo;

use super::param_texts::{ParamText, ParamTexts, TextSite, TypedInto};

#[derive(Debug, Default)]
pub struct PluginParamTable {
    by_device: HashMap<u64, DeviceParams>,
    generation: u64,
    /// 打った文字を読んでもらう要求の番号。
    typed_requests: u64,
}

#[derive(Debug)]
struct DeviceParams {
    infos: Vec<PluginParamInfo>,
    /// param id → `infos` の位置。同じ id が複数あれば最初の 1 つ (表を前から探したときと同じ答え)。
    by_id: HashMap<u32, usize>,
    /// 値の文字の控え。描く側が引くので内側で書く。
    texts: RefCell<ParamTexts>,
}

impl PluginParamTable {
    /// `device_id` の param 表 (host の送った順)。
    pub fn get(&self, device_id: &u64) -> Option<&[PluginParamInfo]> {
        self.by_device.get(device_id).map(|d| d.infos.as_slice())
    }

    /// `device_id` の `param_id` の情報。
    pub fn info(&self, device_id: u64, param_id: u32) -> Option<&PluginParamInfo> {
        let device = self.by_device.get(&device_id)?;
        device.infos.get(*device.by_id.get(&param_id)?)
    }

    /// `device_id` の表を host が送ってきた表で置き換える。
    pub fn insert(&mut self, device_id: u64, infos: Vec<PluginParamInfo>) {
        let mut by_id = HashMap::with_capacity(infos.len());
        for (i, info) in infos.iter().enumerate() {
            by_id.entry(info.id).or_insert(i);
        }
        self.by_device.insert(device_id, DeviceParams { infos, by_id, texts: RefCell::default() });
        self.generation += 1;
    }

    /// `device_id` の `param_id` が値 `value` のときの文字。表の無い device には聞かない。
    pub(crate) fn text(&self, device_id: u64, param_id: u32, value: f64, site: TextSite) -> ParamText {
        let device = self.by_device.get(&device_id).filter(|d| d.by_id.contains_key(&param_id));
        device.map_or(ParamText::Number, |d| d.texts.borrow_mut().text(param_id, value, site))
    }

    /// 引かれて控えに無かった値を、device ごとに取り出す。
    pub(crate) fn take_wanted_texts(&mut self) -> Vec<(u64, Vec<(u32, f64)>)> {
        let wanted = self.by_device.iter_mut().map(|(id, d)| (*id, d.texts.get_mut().take_wanted()));
        wanted.filter(|(_, values)| !values.is_empty()).collect()
    }

    pub(crate) fn texts_answered(&mut self, device_id: u64, texts: Vec<(u32, f64, Option<String>)>) {
        if let Some(d) = self.by_device.get_mut(&device_id) {
            d.texts.get_mut().answered(texts);
        }
    }

    /// plugin が「値か文字が変わった」と言った。
    pub(crate) fn texts_changed(&mut self, device_id: u64) {
        if let Some(d) = self.by_device.get_mut(&device_id) {
            d.texts.get_mut().mark_stale();
        }
    }

    /// 打った文字の行き先を控え、要求の番号を返す。
    pub(crate) fn expect_typed(&mut self, device_id: u64, into: TypedInto) -> Option<u64> {
        let device = self.by_device.get_mut(&device_id)?;
        self.typed_requests += 1;
        device.texts.get_mut().typed.insert(self.typed_requests, into);
        Some(self.typed_requests)
    }

    pub(crate) fn take_typed(&mut self, device_id: u64, request: u64) -> Option<TypedInto> {
        self.by_device.get_mut(&device_id)?.texts.get_mut().typed.remove(&request)
    }

    /// `device_id` の表を捨てる (device が消えた / unload した)。
    pub fn remove(&mut self, device_id: &u64) {
        if self.by_device.remove(device_id).is_some() {
            self.generation += 1;
        }
    }

    /// 全 device の表を捨てる (プロジェクトの差し替え)。
    pub fn clear(&mut self) {
        if !self.by_device.is_empty() {
            self.by_device.clear();
            self.generation += 1;
        }
    }

    /// 表が変わるたびに進む世代 (単調増加)。
    pub fn generation(&self) -> u64 {
        self.generation
    }
}
