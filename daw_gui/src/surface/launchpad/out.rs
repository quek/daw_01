//! Launchpad へ出すもの (LED / DAW Fader / 画面) を「いまの見え方」から決め、前に送ったものとの差だけを
//! メッセージにする。

use super::protocol::{self, FaderSpec, Frame, LED_COUNT, Layout, Led, cc, palette};
use crate::handler::cell_takes::TakePhase;
use super::{CellState, FaderKind, GridModel, Held, Ring, SIZE, TrackMode};

/// bank ごとの 8 本 (音量 / パン / 送り)。
const BANKS: [FaderKind; 3] = [FaderKind::Volume, FaderKind::Pan, FaderKind::Send];

/// 出すもの全部。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Out {
    pub leds: Frame,
    /// フェーダーの位置 (bank × 受け持ちの列)。`None` = その列にフェーダーを出さない。
    pub faders: [[Option<u8>; SIZE]; 3],
    /// 本体に出してほしい画面。
    pub layout: Layout,
}

/// 色 (各 0-127)。
mod colors {
    /// 動ける向きの矢印 / 停止中の Play / 選べるボタン。
    pub const DIM_WHITE: [u8; 3] = [24, 24, 24];
    pub const WHITE: [u8; 3] = [127, 127, 127];
    /// 再生中の Play。
    pub const PLAY: [u8; 3] = [0, 127, 0];
    /// 俯瞰: いま受け持っている塊 (薄い茶、User Guide §5.2)。
    pub const OVERVIEW_CURRENT: [u8; 3] = [80, 48, 20];
    /// 俯瞰: 他の塊 (青)。
    pub const OVERVIEW_OTHER: [u8; 3] = [0, 0, 100];
    pub const ARMED: [u8; 3] = [127, 0, 0];
    /// 録れる空きパッドも。
    pub const DIM_RED: [u8; 3] = [24, 0, 0];
    /// ミュートしていない (鳴る) トラック。
    pub const ACTIVE: [u8; 3] = [127, 90, 0];
    pub const DIM_ACTIVE: [u8; 3] = [20, 14, 0];
    pub const SOLO: [u8; 3] = [0, 40, 127];
    pub const DIM_SOLO: [u8; 3] = [0, 6, 24];
}

/// いま出すべきもの。
#[must_use]
pub fn frame(model: &GridModel, ring: Ring, held: Held, mode: TrackMode) -> Out {
    let mut f: Frame = [Led::Off; LED_COUNT];
    if held.session {
        overview(&mut f, model, ring);
    } else {
        grid(&mut f, model, ring);
    }
    side_buttons(&mut f, model, ring, held);
    track_rows(&mut f, model, ring, mode);
    Out { leds: f, faders: faders(model, ring), layout: mode.layout() }
}

/// `old` (前に送ったもの、`None` = 何も分からない) から `new` へ変えるメッセージ。
#[must_use]
pub fn diff(old: Option<&Out>, new: &Out) -> Vec<Vec<u8>> {
    let mut msgs = Vec::new();
    // フェーダーの組 (出す列と色) が変わった bank は組み直す。組み直した bank は位置を全部送り直す (組み直しで
    // 本体の位置が消えても、値の変わっていない列が 0 のまま残らないように)。
    let mut rebuilt = [false; 3];
    for (b, kind) in BANKS.iter().enumerate() {
        let visible = |o: &Out| o.faders[b].map(|v| v.is_some());
        if old.is_none_or(|o| visible(o) != visible(new)) {
            msgs.push(bank_setup(b, *kind, &new.faders[b]));
            rebuilt[b] = true;
        }
    }
    msgs.extend(protocol::diff_messages(old.map(|o| &o.leds), &new.leds));
    for (b, kind) in BANKS.iter().enumerate() {
        for (i, v) in new.faders[b].iter().enumerate() {
            let Some(v) = *v else { continue };
            if rebuilt[b] || old.is_none_or(|o| o.faders[b][i] != Some(v)) {
                msgs.push(protocol::fader_position(kind.cc(i), v));
            }
        }
    }
    if old.is_none_or(|o| o.layout != new.layout) {
        msgs.push(protocol::select_layout(new.layout));
    }
    msgs
}

fn bank_setup(bank: usize, kind: FaderKind, faders: &[Option<u8>; SIZE]) -> Vec<u8> {
    let color = match kind {
        FaderKind::Volume => palette::TURQUOISE,
        FaderKind::Pan => palette::BLUE,
        FaderKind::Send => palette::YELLOW,
    };
    let specs: Vec<FaderSpec> = faders
        .iter()
        .enumerate()
        .map(|(i, v)| FaderSpec {
            #[allow(clippy::cast_possible_truncation)]
            index: i as u8,
            bipolar: kind == FaderKind::Pan,
            cc: kind.cc(i),
            // 色 0 = 出さない (p.16)。トラック / 送りが無い列。
            color: if v.is_some() { color } else { 0 },
        })
        .collect();
    #[allow(clippy::cast_possible_truncation)]
    protocol::fader_bank_setup(bank as u8, kind == FaderKind::Pan, &specs)
}

fn faders(model: &GridModel, ring: Ring) -> [[Option<u8>; SIZE]; 3] {
    let mut out = [[None; SIZE]; 3];
    for col in 0..SIZE {
        let Some(t) = model.tracks.get(ring.track + col) else { continue };
        out[0][col] = Some(t.volume);
        out[1][col] = Some(t.pan);
        out[2][col] = t.send;
    }
    out
}

fn grid(f: &mut Frame, model: &GridModel, ring: Ring) {
    for row in 0..SIZE {
        let scene = model.scenes.get(ring.scene + row);
        if let Some(scene) = scene {
            f[usize::from(protocol::scene_button(row))] = Led::Rgb(scene.color);
        }
        for col in 0..SIZE {
            let Some(track) = model.tracks.get(ring.track + col) else { continue };
            f[usize::from(protocol::pad(row, col))] = match scene.and_then(|s| track.cell(s.id)) {
                _ if let Some(phase) = track.takes.get(&(ring.scene + row)) => match phase {
                    TakePhase::Waiting | TakePhase::Finishing => Led::Flash { base: [0; 3], color: palette::RED },
                    TakePhase::Recording => Led::Pulse(palette::RED),
                },
                None if track.records => Led::Rgb(colors::DIM_RED),
                None => Led::Off,
                Some(c) => match c.state {
                    CellState::Stopped => Led::Rgb(c.color),
                    // User Guide §5.1: 待機中は緑の点滅、再生中は緑の脈動。
                    CellState::Queued => Led::Flash { base: c.color, color: palette::GREEN },
                    CellState::Playing => Led::Pulse(palette::GREEN),
                },
            };
        }
    }
}

/// 俯瞰 (User Guide §5.2): 1 パッド = 8×8 の塊。いまの塊 = 薄い茶、他 = 青、塊の中で再生中のセルがあれば
/// 緑の脈動。「いまの塊」は受け持ち範囲と重なる塊 — 端で詰めた枠 (トラック 10 本なら 2-9) は 2 つの塊に掛かる。
fn overview(f: &mut Frame, model: &GridModel, ring: Ring) {
    let (t, s) = (model.tracks.len(), model.scenes.len());
    let overlaps = |start: usize, block: usize| start < (block + 1) * SIZE && block * SIZE < start + SIZE;
    for row in 0..SIZE {
        for col in 0..SIZE {
            let (track0, scene0) = (col * SIZE, row * SIZE);
            if track0 >= t.max(1) || scene0 >= s.max(1) {
                continue;
            }
            let current = overlaps(ring.track, col) && overlaps(ring.scene, row);
            let playing = || {
                let scenes = &model.scenes[scene0.min(s)..(scene0 + SIZE).min(s)];
                model.tracks[track0.min(t)..(track0 + SIZE).min(t)].iter().any(|tr| {
                    scenes.iter().any(|sc| tr.cell(sc.id).is_some_and(|c| c.state == CellState::Playing))
                })
            };
            f[usize::from(protocol::pad(row, col))] = if current {
                Led::Rgb(colors::OVERVIEW_CURRENT)
            } else if playing() {
                Led::Pulse(palette::GREEN)
            } else {
                Led::Rgb(colors::OVERVIEW_OTHER)
            };
        }
    }
}

/// 矢印 / Play / 左端の修飾 (Clear / Duplicate / Quantise)。daw_01 に当たるものが無い Record / Fixed Length は
/// 消したまま (Q8)。
fn side_buttons(f: &mut Frame, model: &GridModel, ring: Ring, held: Held) {
    let lit = |on: bool| if on { Led::Rgb(colors::DIM_WHITE) } else { Led::Off };
    let end = Ring { track: usize::MAX, scene: usize::MAX }.clamped(model.tracks.len(), model.scenes.len());
    f[usize::from(cc::UP)] = lit(ring.scene > 0);
    f[usize::from(cc::DOWN)] = lit(ring.scene < end.scene);
    f[usize::from(cc::LEFT)] = lit(ring.track > 0);
    f[usize::from(cc::RIGHT)] = lit(ring.track < end.track);
    f[usize::from(cc::PLAY)] = Led::Rgb(if model.playing { colors::PLAY } else { colors::DIM_WHITE });
    for (button, down) in [(cc::CLEAR, held.clear), (cc::DUPLICATE, held.duplicate), (cc::QUANTISE, held.quantise)] {
        f[usize::from(button)] = Led::Rgb(if down { colors::WHITE } else { colors::DIM_WHITE });
    }
}

/// 下段 (モード) と上段 (トラックごと)。
fn track_rows(f: &mut Frame, model: &GridModel, ring: Ring, mode: TrackMode) {
    for b in [cc::RECORD_ARM, cc::MUTE, cc::SOLO, cc::VOLUME, cc::PAN, cc::SENDS, cc::STOP_CLIP] {
        f[usize::from(b)] = Led::Rgb(if mode.button() == Some(b) { colors::WHITE } else { colors::DIM_WHITE });
    }
    for col in 0..SIZE {
        let Some(t) = model.tracks.get(ring.track + col) else { continue };
        let pick = |on: bool, bright: [u8; 3], dim: [u8; 3]| Led::Rgb(if on { bright } else { dim });
        #[allow(clippy::cast_possible_truncation)]
        let led = usize::from(cc::TRACK_SELECT_FIRST + col as u8);
        f[led] = match mode {
            TrackMode::RecordArm => pick(t.armed, colors::ARMED, colors::DIM_RED),
            TrackMode::Mute => pick(!t.muted, colors::ACTIVE, colors::DIM_ACTIVE),
            TrackMode::Solo => pick(t.soloed, colors::SOLO, colors::DIM_SOLO),
            TrackMode::StopClip => pick(t.launcher_playing, colors::ARMED, colors::DIM_RED),
            TrackMode::Select | TrackMode::Volume | TrackMode::Pan | TrackMode::Sends => {
                pick(t.selected, colors::WHITE, t.color)
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// リファレンス p.16 の例 (縦の bank 0、左端を水色の片側 CC 7) と同じ形の SysEx を作れる。
    #[test]
    fn fader_setup_has_the_reference_layout() {
        let m = protocol::fader_bank_setup(0, false, &[FaderSpec { index: 0, bipolar: false, cc: 7, color: 0x25 }]);
        assert_eq!(m, [0xF0, 0x00, 0x20, 0x29, 0x02, 0x0E, 0x01, 0x00, 0x00, 0x00, 0x00, 0x07, 0x25, 0xF7]);
    }
}
