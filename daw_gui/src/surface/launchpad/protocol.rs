//! Launchpad Pro MK3 の DAW ポートで交わすメッセージ (Programmer's Reference Manual)。
//!
//! - SysEx の頭は `F0 00 20 29 02 0E` (p.6)。
//! - DAW モード: `… 10 <mode> F7`、`mode` = 0 Standalone / 1 DAW (p.14)。DAW モードにしてから
//!   Session の画面 (`… 00 00 00 00 F7`、layout 0 = Session、p.6-7) を選ぶ。
//! - LED (DAW ポート、p.14): ch1 = 静止、ch2 = 点滅、ch3 = 脈動。パッドはノート、まわりのボタンは CC で、
//!   velocity / 値がパレットの番号。点滅は「静止 (か脈動) の色」と「点滅で送った色」を拍に合わせて交互に出す
//!   (p.11)。ch1 の 0 で静止・点滅・脈動をまとめて消せる (p.12 例 4)。
//! - RGB は SysEx `… 03 { 03 <led> <r> <g> <b> }… F7` (各 0-127、1 通に 106 個まで、p.12-13)。LED の番号は
//!   Programmer モードの番号 (= Session と同じ並び)。
//! - 番号: 8×8 は下の行から 11-18 … 81-88 (行 × 10 + 列)。右端のシーンのボタンは 19-89、左端は 10-80、
//!   上端は 90 (Shift) - 98、ロゴ 99、下の 2 段は 101-108 (トラック選択) と 1-8 (トラック操作) (p.18)。

/// SysEx の頭 (方向によらず同じ)。
const HEADER: [u8; 6] = [0xF0, 0x00, 0x20, 0x29, 0x02, 0x0E];
const SYSEX_END: u8 = 0xF7;
/// LED の SysEx 1 通に入れる数の上限 (仕様の上限は 106)。
const MAX_SPECS_PER_SYSEX: usize = 100;

/// パレットの番号 (p.11-13 と p.16 の例で色名が書かれているもの)。
pub mod palette {
    /// 赤 (p.12 の例 1: 05h)。
    pub const RED: u8 = 0x05;
    /// 明るい緑 (p.13 の例: 15h = 明るい緑 / 17h = 暗い緑)。
    pub const GREEN: u8 = 0x15;
    /// 水色 (p.13 の例 25h = turquoise、p.16 の音量フェーダーの例も 25h)。
    pub const TURQUOISE: u8 = 0x25;
    /// 青 (p.12 の例 3: 2Dh)。
    pub const BLUE: u8 = 0x2D;
    /// 黄 (p.13 の例: 0Dh)。
    pub const YELLOW: u8 = 0x0D;
}

/// ボタン (CC) の番号。
pub mod cc {
    pub const RECORD: u8 = 10;
    pub const PLAY: u8 = 20;
    pub const FIXED_LENGTH: u8 = 30;
    pub const QUANTISE: u8 = 40;
    pub const DUPLICATE: u8 = 50;
    pub const CLEAR: u8 = 60;
    pub const DOWN: u8 = 70;
    pub const UP: u8 = 80;
    pub const SHIFT: u8 = 90;
    pub const LEFT: u8 = 91;
    pub const RIGHT: u8 = 92;
    pub const SESSION: u8 = 93;
    pub const LOGO: u8 = 99;
    /// 下段 (トラック操作) の左から (User Guide §5.4)。
    pub const RECORD_ARM: u8 = 1;
    pub const MUTE: u8 = 2;
    pub const SOLO: u8 = 3;
    pub const VOLUME: u8 = 4;
    pub const PAN: u8 = 5;
    pub const SENDS: u8 = 6;
    pub const DEVICE: u8 = 7;
    pub const STOP_CLIP: u8 = 8;
    /// 上段 (トラック選択) の左端。
    pub const TRACK_SELECT_FIRST: u8 = 101;
}

/// LED の番号の範囲 (配列の大きさ)。
pub const LED_COUNT: usize = 109;

/// つないだときに送るもの。
#[must_use]
pub fn init_messages() -> Vec<Vec<u8>> {
    vec![sysex(&[0x10, 0x01]), select_layout(Layout::Session)]
}

/// 本体の画面 (こちらが選ぶもの)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Session,
    /// DAW Fader の画面 (`bank` = 0 音量 / 1 パン / 2 送り / 3 デバイス、p.16)。
    Fader(u8),
}

/// 画面を選ぶ (p.6-7: `00 <layout> <page> 00`、layout 0 = Session / 1 = Fader、Fader の page = bank)。
#[must_use]
pub fn select_layout(layout: Layout) -> Vec<u8> {
    match layout {
        Layout::Session => sysex(&[0x00, 0x00, 0x00, 0x00]),
        Layout::Fader(bank) => sysex(&[0x00, 0x01, bank, 0x00]),
    }
}

/// DAW Fader の 1 本 (p.16)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaderSpec {
    /// 左から (縦) / 上から (横) 0-7。
    pub index: u8,
    /// 中央が 0 の両側 (パン)。
    pub bipolar: bool,
    /// このフェーダーの CC 番号 (ch5 で位置を送り合う)。
    pub cc: u8,
    /// パレットの色。0 = 出さない (トラックが無い列)。
    pub color: u8,
}

/// DAW Fader の bank を組む (p.16: `01 <bank> <向き> {<番号> <種類> <CC> <色>}…`、向き 0 = 縦 / 1 = 横)。
#[must_use]
pub fn fader_bank_setup(bank: u8, horizontal: bool, faders: &[FaderSpec]) -> Vec<u8> {
    let mut body = vec![0x01, bank, u8::from(horizontal)];
    for f in faders {
        body.extend_from_slice(&[f.index, u8::from(f.bipolar), f.cc, f.color]);
    }
    sysex(&body)
}

/// DAW Fader の位置 (ch5 の CC、p.14)。
#[must_use]
pub fn fader_position(cc: u8, value: u8) -> Vec<u8> {
    vec![0xB4, cc, value.min(127)]
}

/// 離すときに送るもの。
#[must_use]
pub fn exit_messages() -> Vec<Vec<u8>> {
    vec![sysex(&[0x10, 0x00])]
}

fn sysex(body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(HEADER.len() + body.len() + 1);
    m.extend_from_slice(&HEADER);
    m.extend_from_slice(body);
    m.push(SYSEX_END);
    m
}

/// 8×8 のパッドの番号。`row` は上から 0-7、`col` は左から 0-7。
#[must_use]
pub fn pad(row: usize, col: usize) -> u8 {
    debug_assert!(row < 8 && col < 8);
    #[allow(clippy::cast_possible_truncation)]
    let n = ((8 - row) * 10 + col + 1) as u8;
    n
}

/// 右端のシーンのボタンの番号 (`row` は上から 0-7)。
#[must_use]
pub fn scene_button(row: usize) -> u8 {
    debug_assert!(row < 8);
    #[allow(clippy::cast_possible_truncation)]
    let n = ((8 - row) * 10 + 9) as u8;
    n
}

/// パッドの番号なら (上からの行, 左からの列)。
#[must_use]
pub fn pad_position(note: u8) -> Option<(usize, usize)> {
    let (r, c) = (usize::from(note / 10), usize::from(note % 10));
    ((1..=8).contains(&r) && (1..=8).contains(&c)).then(|| (8 - r, c - 1))
}

/// シーンのボタンの番号なら上からの行。
#[must_use]
pub fn scene_row(cc: u8) -> Option<usize> {
    let r = usize::from(cc / 10);
    (cc % 10 == 9 && (1..=8).contains(&r)).then(|| 8 - r)
}

/// パッド (ノートで光らせる) か。
fn is_pad(led: u8) -> bool {
    pad_position(led).is_some()
}

/// こちらが光らせる LED か。上端の Session / Note / Chord / Custom / Sequencer / Projects (93-98) は本体が
/// 自分のモードを示すのに使う (DAW モードに入ると Session が点く、p.14) ので触らない。Shift (90) と
/// ロゴ (99) も本体に任せる。
#[must_use]
pub fn host_controlled(led: u8) -> bool {
    let (tens, ones) = (led / 10, led % 10);
    is_pad(led)
        || ((1..=8).contains(&tens) && (ones == 0 || ones == 9))
        || matches!(led, 1..=8 | 101..=108 | cc::LEFT | cc::RIGHT)
}

/// 1 つの LED の見え方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Led {
    #[default]
    Off,
    /// 静止 (RGB、各 0-127)。
    Rgb([u8; 3]),
    /// `base` と パレットの `color` を交互に (拍に合わせて点滅)。
    Flash { base: [u8; 3], color: u8 },
    /// パレットの `color` で脈動。
    Pulse(u8),
}

/// 全 LED のぶんの見え方 (番号で引く)。
pub type Frame = [Led; LED_COUNT];

/// `old` (前に送ったもの、`None` = 何も分からない) から `new` へ変えるメッセージ。変わったものだけ。
#[must_use]
pub fn diff_messages(old: Option<&Frame>, new: &Frame) -> Vec<Vec<u8>> {
    let mut clears = Vec::new();
    let mut specs: Vec<[u8; 5]> = Vec::new();
    let mut animated = Vec::new();
    for (i, led) in new.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let n = i as u8;
        if !host_controlled(n) || old.is_some_and(|o| o[i] == *led) {
            continue;
        }
        let (note_or_cc, ch2, ch3) = if is_pad(n) { (0x90, 0x91, 0x92) } else { (0xB0, 0xB1, 0xB2) };
        // 前の点滅 / 脈動を残さないよう、まず消す (ch1 の 0 は静止・点滅・脈動をまとめて消す)。
        clears.push(vec![note_or_cc, n, 0]);
        match *led {
            Led::Off => {}
            Led::Rgb(rgb) => specs.push(rgb_spec(n, rgb)),
            Led::Flash { base, color } => {
                specs.push(rgb_spec(n, base));
                animated.push(vec![ch2, n, color]);
            }
            Led::Pulse(color) => animated.push(vec![ch3, n, color]),
        }
    }
    let mut out = clears;
    for chunk in specs.chunks(MAX_SPECS_PER_SYSEX) {
        let mut body = vec![0x03];
        for s in chunk {
            body.extend_from_slice(s);
        }
        out.push(sysex(&body));
    }
    out.extend(animated);
    out
}

fn rgb_spec(led: u8, [r, g, b]: [u8; 3]) -> [u8; 5] {
    [0x03, led, r.min(127), g.min(127), b.min(127)]
}

/// DAW ポートから来たもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// 8×8 のパッド (上からの行, 左からの列)。
    Pad { row: usize, col: usize, pressed: bool },
    /// まわりのボタン (CC の番号)。
    Button { cc: u8, pressed: bool },
    /// DAW Fader を動かした (ch5 の CC)。
    Fader { cc: u8, value: u8 },
    /// 画面 (layout) が替わった (Session = 0)。
    Layout(u8),
}

/// 来たものを読む。関係ないもの (アフタータッチ / 知らない SysEx) は `None`。
///
/// Session のパッドはノート、ボタンは CC で、どちらも ch1 (p.15)。押すと 0 より大きい値、離すと 0
/// (ノートの離しはベロシティ 0 のノートオン、p.6)。
#[must_use]
pub fn parse(bytes: &[u8]) -> Option<Input> {
    match bytes {
        [0x90, note, vel] => pad_position(*note).map(|(row, col)| Input::Pad { row, col, pressed: *vel > 0 }),
        [0x80, note, _] => pad_position(*note).map(|(row, col)| Input::Pad { row, col, pressed: false }),
        [0xB0, cc, value] => Some(Input::Button { cc: *cc, pressed: *value > 0 }),
        [0xB4, cc, value] => Some(Input::Fader { cc: *cc, value: *value }),
        [0xF0, 0x00, 0x20, 0x29, 0x02, 0x0E, 0x00, layout, ..] => Some(Input::Layout(*layout)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// リファレンス p.13 の例 (左下を静止の黄、隣を点滅の緑、その隣を脈動の水色) と同じ形の SysEx を作れる。
    #[test]
    fn sysex_led_message_has_the_reference_layout() {
        let mut frame: Frame = [Led::Off; LED_COUNT];
        frame[11] = Led::Rgb([127, 127, 0]);
        let msgs = diff_messages(None, &frame);
        let rgb = msgs.iter().find(|m| m.first() == Some(&0xF0)).expect("one sysex");
        assert_eq!(rgb, &[0xF0, 0x00, 0x20, 0x29, 0x02, 0x0E, 0x03, 0x03, 11, 127, 127, 0, 0xF7]);
    }
}
