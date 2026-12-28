//! MIDI の入出力 (`docs/plan_midi_devices_launchpad.md`)。
//!
//! - [`hub`]: ポートの列挙 / open / close / 送信を 1 本のスレッド (`midi-hub`) に集める。起動中の抜き差しも
//!   ここが 1 秒ごとの列挙で拾う。
//! - [`ports`]: 列挙したポート名を「演奏用の入力」と「コントローラー」に振り分ける (純関数)。
//! - `unplug`: 列挙の合間に抜けたポートを、ALSA の知らせで知る (挿し直されると、列挙では見分けられない)。
//! - `dispatch`: 演奏用の入力が受けたメッセージを `AppEvent` へ流す。

mod dispatch;
pub mod hub;
pub mod ports;
mod unplug;

/// CC をボタンとして読むとき、値がこれ以上なら押している (パッドの CC モードの慣例)。
pub const CC_PRESSED: u8 = 64;

/// hub が見つけた MIDI 機器の一覧 (設定画面に出すもの)。hub が列挙のたびに作り、変わったときだけ GUI へ送る。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MidiDevices {
    /// 演奏用の入力 (コントローラーが専有するポートは含まない)。列挙順。
    pub inputs: Vec<InputStatus>,
    /// 見つかったコントローラー。
    pub controllers: Vec<ControllerStatus>,
}

/// 演奏用の入力 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputStatus {
    /// ポート名 (同じ名前が複数あるときは 2 つ目以降に ` (2)` などが付く)。ON/OFF の保存もこの名前で行う。
    pub name: String,
    /// 開いていて、演奏が届く状態か。
    pub open: bool,
    /// 開けなかった理由 (ON なのに開けなかったときだけ)。
    pub error: Option<String>,
}

/// コントローラー 1 台。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerStatus {
    /// 住所 (DAW 用の入力ポート名)。ON/OFF の保存と、GUI ↔ hub の宛先はこの名前で行う。
    pub id: std::sync::Arc<str>,
    pub kind: crate::surface::ControllerKind,
    /// 開いていて、操作できる状態か。
    pub open: bool,
    /// 開けなかった理由。
    pub error: Option<String>,
}

impl MidiDevices {
    /// ステータスバー / MIDI Capture に出す「いま演奏が届く入力」の言い方。無ければ空。
    #[must_use]
    pub fn input_label(&self) -> String {
        let mut open = self.inputs.iter().filter(|i| i.open).map(|i| i.name.as_str());
        let Some(first) = open.next() else {
            return String::new();
        };
        match open.count() {
            0 => first.to_string(),
            rest => format!("{first} ほか {rest}"),
        }
    }
}
