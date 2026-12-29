//! Launchpad Pro MK3 をセッションの操作に使う (`docs/plan_midi_devices_launchpad.md` §3)。
//!
//! 8×8 は **縦の列 = トラック (Mixer に見えているストリップの順)、横の行 = シーン** (Live / Bitwig の Mix ビュー
//! と同じ向き)。受け持ち範囲 ([`Ring`]) は左上の位置 (トラックの位置, シーンの位置) で持つ (Live のセッション
//! リングと同じ。トラックを並べ替えても枠は同じ場所に留まる)。
//!
//! 下の 2 段 (User Guide §5.4): 下段の Record Arm / Mute / Solo / Stop Clip で上段 (トラック選択) の役割を替え、
//! Volume / Pan / Sends で 8×8 を 8 本のフェーダーにする ([`TrackMode`])。Device は daw_01 に当たるものが無いので
//! 割り当てない (Q8)。モードのボタンを長押ししてから離すと、押す前のモードへ戻る (§5.7 Momentary View Switching)。
//!
//! ここは **AppData を知らない**: 見え方は [`GridModel`] (handler が組む) から [`out::frame`] で決め、押されたもの
//! は [`Launchpad::input`] が [`Action`] にして返す (handler が実行する)。

pub mod out;
pub mod protocol;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::model::ClipKey;
use common::protocol::ProjectKey;

use crate::event_launcher::{LauncherCellKey, LauncherEvent, LauncherRow};
use crate::handler::cell_takes::TakePhase;
use crate::state::HeldPress;
use protocol::{Input, Layout, cc};

/// 8×8 の一辺。
pub const SIZE: usize = 8;

/// モードのボタンをこれより長く押してから離したら、押す前のモードへ戻す (§5.7)。
const MOMENTARY_HOLD: Duration = Duration::from_millis(400);

/// フェーダーの CC 番号の先頭 (bank ごとに 8 つずつ: 音量 / パン / 送り)。ch5 なのでセッションの CC と混ざらない。
pub const FADER_CC_BASE: u8 = 0x20;

/// 受け持ち範囲の左上 (トラックの位置, シーンの位置)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ring {
    pub track: usize,
    pub scene: usize,
}

impl Ring {
    /// 曲のトラック数 / シーン数に収める (8 つ分が埋まる位置まで。足りなければ 0)。シーンは、録れるように次の空き列まで。
    #[must_use]
    pub fn clamped(self, tracks: usize, scenes: usize) -> Self {
        Self { track: self.track.min(tracks.saturating_sub(SIZE)), scene: self.scene.min((scenes + 1).saturating_sub(SIZE)) }
    }
}

/// 押している修飾のボタン。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    pub shift: bool,
    pub clear: bool,
    pub duplicate: bool,
    pub quantise: bool,
    /// Session を押している間は俯瞰 (1 パッド = 8×8 の塊)。
    pub session: bool,
}

/// 下の 2 段の役割 (下段のボタンで選ぶ)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrackMode {
    /// 上段 = トラックを選ぶ (どのモードも選んでいないとき)。
    #[default]
    Select,
    RecordArm,
    Mute,
    Solo,
    StopClip,
    /// 8×8 = 音量のフェーダー。
    Volume,
    /// 8×8 = パンのフェーダー (横向き、上から左のトラック)。
    Pan,
    /// 8×8 = 先頭の送りのフェーダー。
    Sends,
}

impl TrackMode {
    fn from_cc(cc: u8) -> Option<Self> {
        Some(match cc {
            cc::RECORD_ARM => Self::RecordArm,
            cc::MUTE => Self::Mute,
            cc::SOLO => Self::Solo,
            cc::VOLUME => Self::Volume,
            cc::PAN => Self::Pan,
            cc::SENDS => Self::Sends,
            cc::STOP_CLIP => Self::StopClip,
            _ => return None,
        })
    }

    /// このモードのボタン (Select は無い)。
    #[must_use]
    pub fn button(self) -> Option<u8> {
        Some(match self {
            Self::Select => return None,
            Self::RecordArm => cc::RECORD_ARM,
            Self::Mute => cc::MUTE,
            Self::Solo => cc::SOLO,
            Self::StopClip => cc::STOP_CLIP,
            Self::Volume => cc::VOLUME,
            Self::Pan => cc::PAN,
            Self::Sends => cc::SENDS,
        })
    }

    /// フェーダーのモードなら DAW Fader の bank (p.16: 0 音量 / 1 パン / 2 送り)。
    #[must_use]
    pub fn fader_bank(self) -> Option<u8> {
        match self {
            Self::Volume => Some(0),
            Self::Pan => Some(1),
            Self::Sends => Some(2),
            _ => None,
        }
    }

    /// このモードで本体に出してほしい画面。
    #[must_use]
    pub fn layout(self) -> Layout {
        self.fader_bank().map_or(Layout::Session, Layout::Fader)
    }
}

/// フェーダーの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaderKind {
    Volume,
    Pan,
    Send,
}

impl FaderKind {
    fn from_cc(cc: u8) -> Option<(Self, usize)> {
        let i = cc.checked_sub(FADER_CC_BASE)?;
        let kind = match i / 8 {
            0 => Self::Volume,
            1 => Self::Pan,
            2 => Self::Send,
            _ => return None,
        };
        Some((kind, usize::from(i % 8)))
    }

    /// このフェーダーの CC 番号 (`index` = 受け持ちの中の位置 0-7)。
    #[must_use]
    pub fn cc(self, index: usize) -> u8 {
        let bank = match self {
            Self::Volume => 0,
            Self::Pan => 1,
            Self::Send => 2,
        };
        #[allow(clippy::cast_possible_truncation)]
        let i = (index % SIZE) as u8;
        FADER_CC_BASE + bank * 8 + i
    }
}

/// つないでいる Launchpad 1 台の状態 (session-only)。
#[derive(Debug, Clone)]
pub struct Launchpad {
    /// コントローラーの住所 (hub の宛先)。
    pub id: Arc<str>,
    pub ring: Ring,
    pub held: Held,
    pub mode: TrackMode,
    /// モードのボタンを押した瞬間 (押す前のモード, 時刻)。長押しして離したら戻す。
    mode_press: Option<(u8, TrackMode, Instant)>,
    /// 押したままのパッドと、シーンのボタン。
    held_pads: [[Option<HeldPress>; SIZE]; SIZE],
    held_scenes: [Option<HeldPress>; SIZE],
    /// 最後に送ったもの。`None` = 本体の状態が分からない (つないだ直後) ので全部送る。
    pub sent: Option<Box<out::Out>>,
    /// 本体が最後に知らせた画面 (layout、0 = Session)。DAW モードに入れて Session を選ぶと届く (p.7)。
    pub layout: Option<u8>,
}

/// LED / フェーダーを決めるのに要るもの。
#[derive(Debug, Clone, PartialEq)]
pub struct GridModel {
    /// どのタブの見え方か。
    pub project: ProjectKey,
    /// Mixer に見えているストリップの順。
    pub tracks: Vec<GridTrack>,
    /// `Song.scenes` の順。
    pub scenes: Vec<GridScene>,
    /// トランスポートが再生中か。
    pub playing: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridTrack {
    pub id: u32,
    /// 純粋なグループ (セルはまとめセル — 撃つと子を一斉に撃つ。編集の対象にはならない)。
    pub group: bool,
    /// (シーンの id, セル)。
    pub cells: Vec<(u32, GridCell)>,
    /// 録音中の場所 (表示順の列の位置。まだ無い列も)。
    pub takes: HashMap<usize, TakePhase>,
    /// 空の場所を押すと録音が始まる。
    pub records: bool,
    /// トラックの色 (各 0-127)。
    pub color: [u8; 3],
    pub armed: bool,
    pub muted: bool,
    pub soloed: bool,
    pub selected: bool,
    /// ランチャーのセルが鳴っているか録音中 (Stop Clip で止められる)。
    pub launcher_playing: bool,
    /// フェーダーの位置 (0-127): 音量 / パン / 先頭の送り (送りが無ければ `None`)。
    pub volume: u8,
    pub pan: u8,
    pub send: Option<u8>,
}

impl GridTrack {
    fn cell(&self, scene_id: u32) -> Option<&GridCell> {
        self.cells.iter().find(|(s, _)| *s == scene_id).map(|(_, c)| c)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridCell {
    pub clip_id: u32,
    /// LED の色 (各 0-127)。
    pub color: [u8; 3],
    pub state: CellState,
}

/// 並びは、まとめセルに出す優先の低い順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CellState {
    Stopped,
    Playing,
    /// 撃って、量子化の境界を待っている。
    Queued,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridScene {
    pub id: u32,
    pub color: [u8; 3],
}

/// 押された結果、handler にしてほしいこと。
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// セル / シーンを撃つ、行を止める。
    Launch(LauncherEvent),
    /// 撃ったパッド / シーンのボタンを離した。
    Release(HeldPress),
    /// セルを選ぶ (撃たない)。
    SelectCell { track_id: u32, scene_id: u32 },
    /// セルを消す。
    DeleteCell { track_id: u32, scene_id: u32 },
    /// セルを複製する (ランチャーの Ctrl+D と同じ)。
    DuplicateCell { track_id: u32, scene_id: u32 },
    /// セルのノートを 1/16 へクオンタイズする。
    QuantizeCell { track_id: u32, scene_id: u32 },
    /// トラックを選ぶ / 録音待機・ミュート・ソロを切り替える。
    SelectTrack(u32),
    ToggleArm(u32),
    ToggleMute(u32),
    ToggleSolo(u32),
    /// フェーダーを動かした (`value` 0-127)。
    Fader { kind: FaderKind, track_id: u32, value: u8 },
    Undo,
    Redo,
    ToggleMetronome,
    /// 再生 / 停止。
    TogglePlay,
    /// 受け持ち範囲が動いた (画面を追わせる)。
    RingMoved(Ring),
}

impl Launchpad {
    #[must_use]
    pub fn new(id: Arc<str>) -> Self {
        Self {
            id,
            ring: Ring::default(),
            held: Held::default(),
            mode: TrackMode::default(),
            mode_press: None,
            held_pads: Default::default(),
            held_scenes: Default::default(),
            sent: None,
            layout: None,
        }
    }

    /// 来たものを読んで、してほしいことを返す。修飾のボタン / モード / 受け持ち範囲はここで更新する。
    pub fn input(&mut self, input: Input, model: &GridModel, now: Instant) -> Vec<Action> {
        match input {
            Input::Pad { row, col, pressed } => self.pad(row, col, pressed, model),
            Input::Button { cc, pressed } => match protocol::scene_row(cc) {
                Some(row) => self.scene(row, pressed, model),
                None => self.button(cc, pressed, model, now).into_iter().collect(),
            },
            Input::Fader { cc, value } => self.fader(cc, value, model).into_iter().collect(),
            Input::Layout(layout) => {
                tracing::info!(controller = %self.id, layout, "Launchpad layout");
                // 別の画面 (Note / Custom / フェーダー) から Session へ戻ったら LED を全部送り直す (本体が Session の
                // LED を持ち続ける保証はリファレンスに無いので、戻るたびに揃える)。
                if layout == 0 && self.layout.is_some_and(|l| l != 0) {
                    self.sent = None;
                }
                self.layout = Some(layout);
                // フェーダーを出している間に本体の Session を押して戻ったら、こちらもフェーダーのモードを降りる
                // (降りないと下段のボタンが「Volume を選んでいる」と光ったまま、8×8 はセルを撃つ)。
                if layout == 0 && self.mode.fader_bank().is_some() {
                    self.mode = TrackMode::Select;
                }
                Vec::new()
            }
        }
    }

    /// 押したままのものを全部離す (閉じた / 開き直した = もう離しが届かないとき)。
    pub fn release_all(&mut self) -> Vec<HeldPress> {
        self.held = Held::default();
        self.held_pads.as_flattened_mut().iter_mut().chain(&mut self.held_scenes).filter_map(Option::take).collect()
    }

    /// 受け持ちの `col` 列目のトラック。
    fn track_at(&self, model: &GridModel, col: usize) -> Option<u32> {
        model.tracks.get(self.ring.track + col).map(|t| t.id)
    }

    fn pad(&mut self, row: usize, col: usize, pressed: bool, model: &GridModel) -> Vec<Action> {
        if !pressed {
            // 撃っていなければ何もしない。
            return self.held_pads[row][col].take().map(Action::Release).into_iter().collect();
        }
        if self.held.session {
            // 俯瞰: 押した塊へ移る。
            let ring = Ring { track: col * SIZE, scene: row * SIZE }.clamped(model.tracks.len(), model.scenes.len());
            return self.move_ring(ring).into_iter().collect();
        }
        let track = model.tracks.get(self.ring.track + col);
        let Some(track) = track else { return Vec::new() };
        let (track_id, scene_index) = (track.id, self.ring.scene + row);
        let held = self.held;
        let modified = held.shift || held.clear || held.duplicate || held.quantise;
        let Some(&GridScene { id: scene_id, .. }) = model.scenes.get(scene_index) else {
            // まだ無い列: ほかの面の同じ場所と同じ (録音待機なら録り始める)。
            if modified {
                return Vec::new();
            }
            let event = match track.group {
                true => LauncherEvent::LaunchBeyond { group: Some(track_id), scene_index, immediate: false },
                false => press_slot(track_id, scene_index),
            };
            return launch(&mut self.held_pads[row][col], model.project, event, None);
        };
        if modified {
            // 修飾つきは押した瞬間だけ (撃たないので、離しも送らない)。
            return vec![if held.shift {
                Action::SelectCell { track_id, scene_id }
            } else if held.clear {
                Action::DeleteCell { track_id, scene_id }
            } else if held.duplicate {
                Action::DuplicateCell { track_id, scene_id }
            } else {
                Action::QuantizeCell { track_id, scene_id }
            }];
        }
        let (event, release) = match track.cell(scene_id) {
            // 撃つものが無い列では、子を止める (`AppData::launch_group`)。
            _ if track.group => {
                let event = LauncherEvent::LaunchGroup { group: track_id, scene_id, pressed: true, immediate: false };
                let release = event.release();
                (event, release)
            }
            // 空セルなら録るか、行を止める (`AppData::press_slot`)。
            cell => (press_slot(track_id, scene_index), cell.map(|c| release_cell(track_id, c.clip_id))),
        };
        launch(&mut self.held_pads[row][col], model.project, event, release)
    }

    fn scene(&mut self, row: usize, pressed: bool, model: &GridModel) -> Vec<Action> {
        let slot = &mut self.held_scenes[row];
        if !pressed {
            return slot.take().map(Action::Release).into_iter().collect();
        }
        let scene_index = self.ring.scene + row;
        let event = match model.scenes.get(scene_index) {
            Some(scene) => LauncherEvent::LaunchScene { scene_id: scene.id, pressed: true, immediate: false },
            None => LauncherEvent::LaunchBeyond { group: None, scene_index, immediate: false },
        };
        let release = event.release();
        launch(slot, model.project, event, release)
    }

    fn button(&mut self, cc: u8, pressed: bool, model: &GridModel, now: Instant) -> Option<Action> {
        let held = &mut self.held;
        match cc {
            cc::SHIFT => held.shift = pressed,
            cc::CLEAR => held.clear = pressed,
            cc::DUPLICATE => held.duplicate = pressed,
            cc::QUANTISE => held.quantise = pressed,
            cc::SESSION => held.session = pressed,
            cc::PLAY if pressed => return Some(Action::TogglePlay),
            cc::UP | cc::DOWN | cc::LEFT | cc::RIGHT if pressed => {
                let r = self.ring;
                let moved = match cc {
                    cc::UP => Ring { scene: r.scene.saturating_sub(1), ..r },
                    cc::DOWN => Ring { scene: r.scene + 1, ..r },
                    cc::LEFT => Ring { track: r.track.saturating_sub(1), ..r },
                    _ => Ring { track: r.track + 1, ..r },
                };
                return self.move_ring(moved.clamped(model.tracks.len(), model.scenes.len()));
            }
            cc::RECORD_ARM..=cc::STOP_CLIP => return self.track_control(cc, pressed, now),
            _ if (cc::TRACK_SELECT_FIRST..cc::TRACK_SELECT_FIRST + 8).contains(&cc) => {
                if !pressed {
                    return None;
                }
                let track_id = self.track_at(model, usize::from(cc - cc::TRACK_SELECT_FIRST))?;
                return Some(match self.mode {
                    TrackMode::RecordArm => Action::ToggleArm(track_id),
                    TrackMode::Mute => Action::ToggleMute(track_id),
                    TrackMode::Solo => Action::ToggleSolo(track_id),
                    TrackMode::StopClip => {
                        let row = LauncherRow::Track(track_id);
                        Action::Launch(LauncherEvent::StopRow { row, immediate: false })
                    }
                    TrackMode::Select | TrackMode::Volume | TrackMode::Pan | TrackMode::Sends => {
                        Action::SelectTrack(track_id)
                    }
                });
            }
            _ => {}
        }
        None
    }

    /// 下段のボタン。Shift と一緒なら Undo / Redo / メトロノーム (§5.6)。そうでなければモードを替える
    /// (同じモードをもう一度押すとトラック選択へ戻す)。長押しして離したら押す前のモードへ戻す (§5.7)。
    fn track_control(&mut self, cc: u8, pressed: bool, now: Instant) -> Option<Action> {
        if pressed && self.held.shift {
            return match cc {
                cc::RECORD_ARM => Some(Action::Undo),
                cc::MUTE => Some(Action::Redo),
                cc::SOLO => Some(Action::ToggleMetronome),
                _ => None,
            };
        }
        let mode = TrackMode::from_cc(cc)?;
        if pressed {
            let before = self.mode;
            self.mode = if before == mode { TrackMode::Select } else { mode };
            self.mode_press = Some((cc, before, now));
        } else if let Some((pressed_cc, before, at)) = self.mode_press.take()
            && pressed_cc == cc
            && now.duration_since(at) >= MOMENTARY_HOLD
        {
            self.mode = before;
        }
        None
    }

    fn fader(&self, cc: u8, value: u8, model: &GridModel) -> Option<Action> {
        let (kind, index) = FaderKind::from_cc(cc)?;
        let track_id = self.track_at(model, index)?;
        Some(Action::Fader { kind, track_id, value })
    }

    fn move_ring(&mut self, ring: Ring) -> Option<Action> {
        (ring != self.ring).then(|| {
            self.ring = ring;
            Action::RingMoved(ring)
        })
    }
}

/// トラックの、表示順で `scene_index` 番目の場所を押す。
fn press_slot(track_id: u32, scene_index: usize) -> LauncherEvent {
    LauncherEvent::PressSlot { row: LauncherRow::Track(track_id), scene_index, immediate: false }
}

/// 撃ったセルの離し。
fn release_cell(track_id: u32, clip_id: u32) -> LauncherEvent {
    let cell = LauncherCellKey::Track(ClipKey { track_id, clip_id });
    LauncherEvent::LaunchCell { cell, pressed: false, immediate: false }
}

/// 撃つ。離しが届かないままもう一度押されたなら、前の押しはここで終わる。
fn launch(slot: &mut Option<HeldPress>, project: ProjectKey, event: LauncherEvent, release: Option<LauncherEvent>) -> Vec<Action> {
    let before = slot.replace(HeldPress::launcher(project, release));
    before.map(Action::Release).into_iter().chain([Action::Launch(event)]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAB: ProjectKey = ProjectKey(1);

    /// 全部の位置にセルがある曲。トラックは 100 から、シーンは 1 から、クリップはシーンの番号 + 10。
    fn model(tracks: usize, scenes: usize) -> GridModel {
        #[allow(clippy::cast_possible_truncation)]
        let cell = |i: usize| {
            let scene_id = 1 + i as u32;
            (scene_id, GridCell { clip_id: 10 + scene_id, color: [1, 1, 1], state: CellState::Stopped })
        };
        GridModel {
            project: TAB,
            #[allow(clippy::cast_possible_truncation)]
            tracks: (0..tracks)
                .map(|i| GridTrack {
                    id: 100 + i as u32,
                    group: false,
                    cells: (0..scenes).map(cell).collect(),
                    takes: HashMap::new(),
                    records: false,
                    color: [1, 1, 1],
                    armed: false,
                    muted: false,
                    soloed: false,
                    selected: false,
                    launcher_playing: false,
                    volume: 0,
                    pan: 64,
                    send: None,
                })
                .collect(),
            #[allow(clippy::cast_possible_truncation)]
            scenes: (0..scenes).map(|i| GridScene { id: 1 + i as u32, color: [1, 1, 1] }).collect(),
            playing: false,
        }
    }

    fn tap(lp: &mut Launchpad, m: &GridModel, cc: u8, held_ms: u64) -> Vec<Action> {
        let t0 = Instant::now();
        let mut acts = lp.input(Input::Button { cc, pressed: true }, m, t0);
        acts.extend(lp.input(Input::Button { cc, pressed: false }, m, t0 + Duration::from_millis(held_ms)));
        acts
    }

    fn pad(lp: &mut Launchpad, m: &GridModel, pressed: bool) -> Vec<Action> {
        lp.input(Input::Pad { row: 0, col: 0, pressed }, m, Instant::now())
    }

    /// 枠を右下へ動かしてから押したパッドが、枠の分だけずれたセルを撃つ (枠の位置を足し忘れると、どこを
    /// 押しても左上の 8×8 が鳴る)。
    #[test]
    fn pads_address_cells_relative_to_the_ring() {
        let m = model(10, 12);
        let mut lp = Launchpad::new(Arc::from("lp"));
        tap(&mut lp, &m, cc::RIGHT, 0);
        tap(&mut lp, &m, cc::DOWN, 0);
        assert_eq!(pad(&mut lp, &m, true), [Action::Launch(press_slot(101, 1))]);
    }

    /// 端で止まる (8 つ分が埋まる位置より先へは動かない)。
    #[test]
    fn ring_stops_where_the_grid_is_still_full() {
        let m = model(9, 3);
        let mut lp = Launchpad::new(Arc::from("lp"));
        for _ in 0..5 {
            tap(&mut lp, &m, cc::RIGHT, 0);
            tap(&mut lp, &m, cc::DOWN, 0);
        }
        assert_eq!(lp.ring, Ring { track: 1, scene: 0 });
    }

    /// 下へは次の空き列まで動け、下の矢印は動ける間だけ点く。
    #[test]
    fn ring_reaches_the_next_empty_scene() {
        let m = model(8, 8);
        let mut lp = Launchpad::new(Arc::from("lp"));
        let down = |lp: &Launchpad| out::frame(&m, lp.ring, lp.held, lp.mode).leds[usize::from(cc::DOWN)] != protocol::Led::Off;
        assert!(down(&lp));
        tap(&mut lp, &m, cc::DOWN, 0);
        tap(&mut lp, &m, cc::DOWN, 0);
        assert_eq!((lp.ring.scene, down(&lp)), (1, false));
    }

    /// 押している間に枠を動かしても、離しは押したときに撃ったセルへ届く (届かないと Gate のセルが握られたまま鳴り
    /// 続ける)。離しが届かないままもう一度押したら、前に撃ったセルを離してから撃つ。
    #[test]
    fn a_pad_lets_go_of_the_cell_it_launched_even_after_the_ring_moved() {
        let m = model(10, 10);
        let mut lp = Launchpad::new(Arc::from("lp"));
        let let_go = |track| Action::Release(HeldPress::launcher(TAB, [release_cell(track, 11)]));
        pad(&mut lp, &m, true);
        tap(&mut lp, &m, cc::RIGHT, 0);
        assert_eq!(pad(&mut lp, &m, true), [let_go(100), Action::Launch(press_slot(101, 0))]);
        tap(&mut lp, &m, cc::RIGHT, 0);
        assert_eq!(pad(&mut lp, &m, false), [let_go(101)]);
    }

    /// 短く押すと切り替わったまま、長押しして離すと押す前へ戻る (§5.7)。
    #[test]
    fn mode_buttons_latch_on_tap_and_revert_after_a_hold() {
        let m = model(8, 8);
        let mut lp = Launchpad::new(Arc::from("lp"));
        tap(&mut lp, &m, cc::MUTE, 50);
        assert_eq!(lp.mode, TrackMode::Mute);
        tap(&mut lp, &m, cc::VOLUME, 800);
        assert_eq!(lp.mode, TrackMode::Mute, "長押しの Volume を離したら Mute へ戻る");
        let acts = lp.input(Input::Button { cc: cc::TRACK_SELECT_FIRST + 2, pressed: true }, &m, Instant::now());
        assert_eq!(acts, [Action::ToggleMute(102)]);
    }
}
