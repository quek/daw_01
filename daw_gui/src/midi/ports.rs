//! 列挙したポート名を「演奏用の入力」と「コントローラー」に振り分ける。
//!
//! コントローラーの DAW 用ポートはコントローラーが専有するので、演奏用の入力の一覧には出さない。
//! 同じ機器の他のポート (Launchpad の Note モードが出す MIDI ポートなど) は普通の入力として残る。
//!
//! ポートは **名前で指す** (列挙の位置で指すと、列挙と open の間に抜き差しがあったとき別のポートを開く)。
//! 名前は [`unique_names`] で重複を付け直したもの。

use crate::surface::ControllerKind;

/// daw_01 が開く口の client の名前。
pub(super) const CLIENT_NAME: &str = "daw_01";

/// 振り分けの結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortPlan {
    /// 演奏用の入力の名前。列挙順。
    pub inputs: Vec<String>,
    /// コントローラー。
    pub controllers: Vec<ControllerPorts>,
}

/// コントローラー 1 台ぶんのポート。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerPorts {
    pub kind: ControllerKind,
    /// DAW 用のポートの名前 (= コントローラーの住所)。入力と出力は同じ名前。
    pub name: String,
}

/// 同じ名前が並んだら 2 つ目以降に ` (2)` ` (3)` … を付ける (同じ機種を 2 台つないだとき、
/// どちらか片方しか ON/OFF できない・保存できない、を防ぐ)。
#[must_use]
pub fn unique_names(raw: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for (i, name) in raw.iter().enumerate() {
        let seen = raw[..i].iter().filter(|n| *n == name).count();
        out.push(if seen == 0 { name.clone() } else { format!("{name} ({})", seen + 1) });
    }
    out
}

/// `inputs` / `outputs` は列挙したポート名 (重複を付け直す前)。
#[must_use]
pub fn plan(inputs: &[String], outputs: &[String]) -> PortPlan {
    let output_names = unique_names(outputs);
    let mut plan = PortPlan::default();
    for (raw, name) in inputs.iter().zip(unique_names(inputs)) {
        // コントローラーへ送る自分の口も「読める口」として並ぶ。開くと、LED の送信が演奏として戻ってくる。
        if raw.strip_prefix(CLIENT_NAME).is_some_and(|rest| rest.starts_with(':')) {
            continue;
        }
        let Some(kind) = ControllerKind::detect_daw_input(raw) else {
            plan.inputs.push(name);
            continue;
        };
        // 出力が見つからなければ光らせられないので使わないが、ポートは専有したまま (演奏用に出すと、
        // パッドを押すたびに鍵盤として鳴る)。
        if output_names.contains(&name) {
            plan.controllers.push(ControllerPorts { kind, name });
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn launchpad_pro_mk3_keeps_note_and_din_ports_as_inputs() {
        let ports = names(&["ESI MIDIMATE eX", "LPProMK3 MIDI", "LPProMK3 DIN", "LPProMK3 DAW"]);
        let p = plan(&ports, &ports);
        assert_eq!(p.inputs, ["ESI MIDIMATE eX", "LPProMK3 MIDI", "LPProMK3 DIN"]);
        assert_eq!(p.controllers.len(), 1);
        assert_eq!(p.controllers[0].name, "LPProMK3 DAW");
    }

    /// LED を送る自分の口を演奏用の入力に出さない (出すと、光らせるたびにノートや CC が弾かれる)。
    #[test]
    fn our_own_output_to_the_controller_is_not_an_input() {
        let ports = names(&["ESI MIDIMATE eX:MIDI 1 28:0", "daw_01:daw_01-controller-out 130:0"]);
        assert_eq!(plan(&ports, &ports).inputs, ["ESI MIDIMATE eX:MIDI 1 28:0"]);
    }

    #[test]
    fn two_identical_devices_get_distinct_names() {
        let p = plan(&names(&["Keystation", "Keystation"]), &[]);
        assert_eq!(p.inputs, ["Keystation", "Keystation (2)"]);
    }
}
