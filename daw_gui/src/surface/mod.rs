//! MIDI コントローラー (コントロールサーフェス)。いまは Novation Launchpad Pro MK3 だけ
//! (`docs/plan_midi_devices_launchpad.md`)。
//!
//! 機種ごとの違い (ポートの見分け方 / つないだとき・離すときに送るもの) は [`ControllerKind`] が持ち、
//! 操作の中身は機種のモジュール ([`launchpad`]) が持つ。

pub mod launchpad;

/// 対応しているコントローラーの機種。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControllerKind {
    /// Novation Launchpad Pro [MK3]。
    LaunchpadProMk3,
}

impl ControllerKind {
    /// DAW 用の入力ポートの名前なら、その機種。
    ///
    /// Launchpad Pro MK3 のポートは 3 つで、3 つ目が DAW 用 (Programmer's Reference p.6)。
    /// 名前に `LPProMK3 DAW` を含む。
    #[must_use]
    pub fn detect_daw_input(name: &str) -> Option<Self> {
        name.contains("LPProMK3 DAW").then_some(Self::LaunchpadProMk3)
    }

    /// 設定画面に出す機種名。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::LaunchpadProMk3 => "Novation Launchpad Pro MK3",
        }
    }

    /// つないだときに送るもの (DAW モードに入れて、セッションの画面にする)。
    #[must_use]
    pub fn init_messages(self) -> Vec<Vec<u8>> {
        match self {
            Self::LaunchpadProMk3 => launchpad::protocol::init_messages(),
        }
    }

    /// 離すとき (終了 / OFF にした) に送るもの (Standalone モードへ戻す)。
    #[must_use]
    pub fn exit_messages(self) -> Vec<Vec<u8>> {
        match self {
            Self::LaunchpadProMk3 => launchpad::protocol::exit_messages(),
        }
    }
}
