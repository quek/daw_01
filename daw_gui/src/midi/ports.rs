//! 列挙したポート名を「演奏用の入力」と「コントローラー」に振り分ける。
//!
//! コントローラーの DAW 用ポートはコントローラーが専有するので、演奏用の入力の一覧には出さない。
//! 同じ機器の他のポート (Launchpad の Note モードが出す MIDI ポートなど) は普通の入力として残る。
//!
//! ポートは **名前で指す** (列挙の位置で指すと、列挙と open の間に抜き差しがあったとき別のポートを開く)。
//! 名前は [`unique_names`] で重複を付け直したもの。

use crate::surface::ControllerKind;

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
    /// DAW 用の入力ポートの名前 (= コントローラーの住所)。
    pub input_name: String,
    /// 対になる出力ポートの名前。
    pub output_name: String,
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
        let Some(kind) = ControllerKind::detect_daw_input(raw) else {
            plan.inputs.push(name);
            continue;
        };
        // 出力が見つからなければ光らせられないので使わないが、ポートは専有したまま (演奏用に出すと、
        // パッドを押すたびに鍵盤として鳴る)。
        let output_name = kind.daw_output_name(&name);
        if output_names.contains(&output_name) {
            plan.controllers.push(ControllerPorts { kind, input_name: name, output_name });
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

    /// 2026-11-29 に Windows 11 + Novation のドライバーで実機から読んだ名前。
    #[test]
    fn launchpad_pro_mk3_on_windows_keeps_note_and_din_ports_as_inputs() {
        let inputs = names(&[
            "ESI MIDIMATE eX",
            "MIDIIN2 (ESI MIDIMATE eX)",
            "LPProMK3 MIDI",
            "MIDIIN2 (LPProMK3 MIDI)",
            "MIDIIN3 (LPProMK3 MIDI)",
        ]);
        let outputs = names(&[
            "Microsoft GS Wavetable Synth",
            "ESI MIDIMATE eX",
            "MIDIOUT2 (ESI MIDIMATE eX)",
            "LPProMK3 MIDI",
            "MIDIOUT2 (LPProMK3 MIDI)",
            "MIDIOUT3 (LPProMK3 MIDI)",
        ]);
        let p = plan(&inputs, &outputs);
        assert_eq!(
            p.inputs,
            ["ESI MIDIMATE eX", "MIDIIN2 (ESI MIDIMATE eX)", "LPProMK3 MIDI", "MIDIIN2 (LPProMK3 MIDI)"]
        );
        assert_eq!(
            p.controllers,
            [ControllerPorts {
                kind: ControllerKind::LaunchpadProMk3,
                input_name: "MIDIIN3 (LPProMK3 MIDI)".into(),
                output_name: "MIDIOUT3 (LPProMK3 MIDI)".into(),
            }]
        );
    }

    #[test]
    fn launchpad_pro_mk3_on_macos_pairs_daw_ports_by_name() {
        let ports = names(&["LPProMK3 MIDI", "LPProMK3 DIN", "LPProMK3 DAW"]);
        let p = plan(&ports, &ports);
        assert_eq!(p.inputs, ["LPProMK3 MIDI", "LPProMK3 DIN"]);
        assert_eq!(p.controllers.len(), 1);
        assert_eq!(p.controllers[0].output_name, "LPProMK3 DAW");
    }

    #[test]
    fn two_identical_devices_get_distinct_names() {
        let p = plan(&names(&["Keystation", "Keystation"]), &[]);
        assert_eq!(p.inputs, ["Keystation", "Keystation (2)"]);
    }
}
