//! MIDI 機器の GUI 側の状態 (`docs/plan_midi_devices_launchpad.md`)。
//!
//! - `disabled`: **OFF にした入力 / コントローラーの名前** (SSoT。`app_config.json` に永続)。載っていないものは ON
//!   (新しく見つかった機器は ON — 挿せば効く)。
//! - `devices`: hub が見つけた機器の一覧 (直近の報告)。
//! - `launchpads`: 開いている Launchpad ごとの操作の状態 (受け持ち範囲 / 押している修飾 / 送った LED)。
//!   session-only。
//! - `held`: 押したままの鍵と CC。session-only。

use std::collections::HashMap;

use common::model::MidiBindInput;

use crate::midi::MidiDevices;
use crate::midi::hub::{Disabled, MidiHub};
use crate::state::HeldPress;
use crate::surface::launchpad::{Launchpad, Ring};

/// 押したままの MIDI 入力 1 つ。
#[derive(Debug)]
pub struct HeldMidi {
    /// ランチャーが受けた (撃った / 割り当てを作った)。`false` = 弾いた音 / つまみ。
    pub taken: bool,
    pub press: HeldPress,
}

#[derive(Default)]
pub struct MidiState {
    /// hub スレッド。窓の無い script 起動 (テスト) では `None` (実機の MIDI 機器を開かない)。
    pub hub: Option<MidiHub>,
    pub disabled: Disabled,
    pub devices: MidiDevices,
    pub launchpads: Vec<Launchpad>,
    /// 押したままの鍵と、値が [`CC_PRESSED`](crate::midi::CC_PRESSED) 以上のままの CC (チャンネル, 入力)。
    pub held: HashMap<(u8, MidiBindInput), HeldMidi>,
    /// Launchpad の受け持ち範囲 (枠) が動いた回数と、動いた先。画面 (ランチャー帯 / Mixer の格子) は自分が最後に
    /// 見た回数と違えば、その枠が見える位置までスクロールする (`docs/plan_midi_devices_launchpad.md` Q7)。
    /// 面が 2 つあるので「立てて、誰かが消す」旗にはしない (先に見た面が消すともう片方が追えない)。枠は
    /// Launchpad ごと = アプリ全体のものなので、タブ (`cur`) には持たない (タブを替えただけで追わない)。
    pub ring_reveal_gen: u64,
    pub ring_reveal: Ring,
    /// 最後に LED を揃えたときの入力の指紋 ([`crate::state::AppData::sync_surfaces`] が変わっていなければ
    /// 何もしない — イベントのたび / フレームのたびに呼ばれるので)。
    pub synced_fingerprint: Option<u64>,
    /// 最後に揃えた時刻 (自動化で動くフェーダーを再生中に追わせる間隔の基準)。
    pub synced_at: Option<std::time::Instant>,
    /// 最後に組んだ見え方 (Launchpad から届いたものを読むときに使う。毎メッセージ組み直さない)。
    pub model: Option<std::sync::Arc<crate::surface::launchpad::GridModel>>,
}

impl MidiState {
    #[must_use]
    pub fn new(disabled: Disabled) -> Self {
        Self { disabled, ..Self::default() }
    }
}
