//! MIDI 機器 (入力デバイス / コントローラー) の GUI イベント (`docs/plan_midi_devices_launchpad.md`)。
//!
//! [`AppEvent::Midi`](crate::event::AppEvent::Midi) が包む。処理は
//! [`AppData::handle_midi_event`](crate::state::AppData::handle_midi_event)。演奏そのもの (ノート / CC) は
//! これまでどおり `AppEvent::MidiNoteOn` などで届く。

use std::sync::Arc;

use crate::midi::MidiDevices;

#[derive(Debug, Clone, PartialEq)]
pub enum MidiEvent {
    /// hub が見つけた機器の一覧が変わった。
    Devices(MidiDevices),
    /// コントローラーを開いた (LED を全部送り直す)。
    ControllerConnected(Arc<str>),
    /// コントローラーから来た 1 メッセージ。
    ControllerInput { controller: Arc<str>, bytes: Vec<u8> },
    /// 演奏用の入力が閉じて (抜いた / OFF にした)、押したままだった CC の離しがもう届かない。値 0 の CC にすると、
    /// つまみに割り当てたパラメータまで 0 になる。
    ControlLost { channel: u8, controller: u8 },
    /// 弾いていた 1 音を終える (MIDI 鍵盤 / 仮想鍵盤を離した)。`chord` = 和音の取り込みにも入れた音 (MIDI 鍵盤だけ)。
    /// `at_ns` = 離した時刻 (`None` = いま)。
    EndPlayedNote { pitch: u8, chord: bool, at_ns: Option<u64> },
    /// 設定画面: 入力デバイスの ON / OFF。
    SetInputEnabled { name: String, enabled: bool },
    /// 設定画面: コントローラーをセッションの操作に使うか。
    SetControllerEnabled { id: String, enabled: bool },
}

impl MidiEvent {
    /// `AppEvent::undo_label` からの委譲。コントローラーからの操作 (セルを消す / ミュート …) は、中で投げる
    /// `AppEvent` のラベルが履歴に出る (外側のラベルが汎用のときだけ内側のラベルが使われる、`SongDoc::begin_event`)。
    #[must_use]
    pub fn undo_label(&self) -> &'static str {
        match self {
            Self::EndPlayedNote { .. } => "MIDI 入力",
            _ => crate::state::song_doc::GENERIC_UNDO_LABEL,
        }
    }
}
