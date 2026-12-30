//! 外部 plugin の param の値を、plugin の返す文字で出し、打った文字も plugin に読んでもらう。
//! 文字を返さない・変な文字を返す plugin の値は数値のまま ([`ParamText::Number`])。

use std::rc::Rc;

use common::model::AutomationTarget;
use common::protocol::PluginCommand;

use crate::app::{AppData, AppEvent};
use crate::event_device::DeviceEvent;
use crate::state::param_texts::{ParamText, TextSite, TypedInto};

impl AppData {
    /// `target` の値 `plain` の文字。内蔵シンセは自分の表示を持つので聞かない。
    pub(crate) fn param_text(&self, target: &AutomationTarget, plain: f64, site: TextSite) -> ParamText {
        match target {
            AutomationTarget::PluginParam { device_id, param_id, .. }
                if self.plugin_node(*device_id).is_none_or(|(p, _)| p.builtin_param_table().is_none()) =>
            {
                self.cur.pipc.plugin_params.text(*device_id, *param_id, plain, site)
            }
            _ => ParamText::Number,
        }
    }

    /// [`Self::param_text`] のうち、いま出せる文字。`None` = 数値で出す。
    pub(crate) fn spelled(&self, target: &AutomationTarget, plain: f64, site: TextSite) -> Option<Rc<str>> {
        match self.param_text(target, plain, site) {
            ParamText::Text(text) => Some(text),
            ParamText::Waiting(last) => last,
            ParamText::Number => None,
        }
    }

    /// `target` の値 `plain` を、単位まで含めて 1 つの文字にする。
    pub(crate) fn value_text(&self, target: &AutomationTarget, plain: f64, site: TextSite) -> String {
        let spelled = self.spelled(target, plain, site);
        spelled.map_or_else(|| self.value_display(target).format_with_unit(plain), |t| t.to_string())
    }

    /// 画面が引いて控えに無かった値を聞く (フレームの終わりに 1 度)。
    pub(crate) fn ask_param_texts(&mut self) {
        for (device_id, values) in self.cur.pipc.plugin_params.take_wanted_texts() {
            self.send_plugin(PluginCommand::AskParamTexts { device: self.dev(device_id), values });
        }
    }

    /// ユーザーが打った文字を plugin に読んでもらう。値は答えが来てから書く。
    pub(crate) fn read_typed_param(&mut self, device_id: u64, param_id: u32, into: TypedInto, text: String) {
        if text.trim().is_empty() {
            return;
        }
        if let Some(request) = self.cur.pipc.plugin_params.expect_typed(device_id, into) {
            self.send_plugin(PluginCommand::ReadParamText { device: self.dev(device_id), request, param_id, text });
        }
    }

    /// 打った文字の答え。plugin が読めなければ (`None`) 何も書かず、欄は元の値の文字へ戻る。
    pub(crate) fn on_typed_param_read(&mut self, device_id: u64, request: u64, value: Option<f64>) {
        let into = self.cur.pipc.plugin_params.take_typed(device_id, request);
        let (Some(into), Some(value)) = (into, value) else { return };
        match into {
            TypedInto::Base { param_id } => {
                self.handle_event(AppEvent::Device(DeviceEvent::SetPluginParam { device_id, param_id, value_real: value }));
            }
            TypedInto::Point(key) => {
                let Some(lane) = self.cur.song_doc.song().automation_lane_by_key(key.clip.track, key.clip.lane) else { return };
                let value = self.value_display(&lane.target).clamp_plain(value);
                // 答えを待つ間に開いた、別の点の入力欄は閉じない。
                let editing = self.cur.peph.editing_automation_point;
                self.handle_event(AppEvent::SetAutomationPointValue { key, value });
                self.cur.peph.editing_automation_point = editing;
            }
        }
    }
}
