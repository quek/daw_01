//! 左ボタンのダブルクリック / トリプルクリックの検出 (`UiHost` が毎フレーム 1 回回す)。
//!
//! 直前の click から閾値 (時間 / 距離) 内の press / release をダブルクリックとみなす。
//! press ベースは「ボタンを放さずにドラッグして長さを決める」操作の起点に使い、release ベースと
//! 独立に消費できる。**途中で閾値以上動いた press → release はドラッグなので、click に数えない** —
//! 数えると、ドラッグを終えてすぐ同じ場所をつかみ直しただけでダブルクリックになる。

use std::time::{Duration, Instant};

use daw_ui_renderer::Rect;

use crate::Ui;
use crate::input::PointerFrame;

/// ダブルクリックとみなす間隔の既定。app 側の「素早い 2 度押し」(キー等) も同じ長さに揃えるため公開する。
pub const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(400);

/// 今フレームに成立したダブルクリックの位置。
pub(crate) struct DoubleClicks {
    /// 2 度目の press。
    pub(crate) press: Option<(f32, f32)>,
    /// 2 度目の release。
    pub(crate) release: Option<(f32, f32)>,
    /// ダブルクリックに続けた 3 度目の press。
    pub(crate) triple_press: Option<(f32, f32)>,
}

pub(crate) struct DoubleClickTracker {
    max_interval: Duration,
    max_px: f32,
    /// 直近の click の `(時刻, x, y)`。ダブルクリックが成立したら消す (3 連打を 2 回と数えない)。
    last_click: Option<(Instant, f32, f32)>,
    /// 直近に成立したダブルクリックの `(時刻, x, y)`。次の click で消す。
    last_double: Option<(Instant, f32, f32)>,
    /// press 位置と、そこから閾値以上離れたことがあるか。離したフレームの座標は press 位置へ
    /// 巻き戻ることがあるので、release 位置だけではドラッグだったか判らない。
    press: Option<((f32, f32), bool)>,
}

impl DoubleClickTracker {
    pub(crate) fn new(max_interval: Duration, max_px: f32) -> Self {
        Self { max_interval, max_px, last_click: None, last_double: None, press: None }
    }

    pub(crate) fn set_threshold(&mut self, max_interval: Duration, max_px: f32) {
        self.max_interval = max_interval;
        self.max_px = max_px;
    }

    /// click とみなす移動量の上限 (px)。
    pub(crate) fn max_px(&self) -> f32 {
        self.max_px
    }

    fn near(&self, click: Option<(Instant, f32, f32)>, now: Instant, (x, y): (f32, f32)) -> bool {
        click.is_some_and(|(t, lx, ly)| {
            now.duration_since(t) < self.max_interval && (x - lx).hypot(y - ly) < self.max_px
        })
    }

    pub(crate) fn update(&mut self, pointer: &PointerFrame, now: Instant) -> DoubleClicks {
        // press を先に評価する: 1 フレームに press と release が両方入った単発の click で、
        // release が更新した `last_click` を相手に成立させないため。
        let press = pointer
            .pos
            .filter(|&p| pointer.primary_just_pressed && self.near(self.last_click, now, p));
        let triple_press = pointer
            .pos
            .filter(|&p| pointer.primary_just_pressed && self.near(self.last_double, now, p));

        if pointer.primary_just_pressed {
            self.press = pointer.pos.map(|p| (p, false));
        }
        if let (Some((from, dragged)), Some(p)) = (&mut self.press, pointer.pos) {
            *dragged |= (p.0 - from.0).hypot(p.1 - from.1) >= self.max_px;
        }
        if !pointer.primary_just_released {
            return DoubleClicks { press, release: None, triple_press };
        }
        if self.press.take().is_some_and(|(_, dragged)| dragged) {
            self.last_click = None;
            self.last_double = None;
            return DoubleClicks { press, release: None, triple_press };
        }
        self.last_double = None;
        let release = pointer.pos.filter(|&p| self.near(self.last_click, now, p));
        if let Some((x, y)) = release {
            self.last_click = None;
            self.last_double = Some((now, x, y));
        } else if let Some((x, y)) = pointer.pos {
            self.last_click = Some((now, x, y));
        }
        DoubleClicks { press, release, triple_press }
    }
}

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// `rect` 内で発生したダブルクリックを 1 度だけ消費する。
    ///
    /// 判定: 直前の `primary_just_released` から `UiHost::set_double_click_threshold`
    /// (default 400ms / 5px) 内に再度 release され、かつ release 位置が `rect` 内なら
    /// `Some((x, y))` を返す。途中で閾値以上動いた (= ドラッグ) release は click に数えない。
    /// 同 frame 内で 2 度目の `take_double_click_in_rect` を呼んでも同 rect の double-click は再消費されない (1 frame で 1 度だけ Some)。
    ///
    /// release ベース (drag と区別しやすい)、UiHost-level global state なので「同時に 2 つの
    /// widget で double-click 中」のようなケースは扱わない (real DAW で発生しない前提)。
    pub fn take_double_click_in_rect(&mut self, rect: Rect) -> Option<(f32, f32)> {
        // modal popup の下に隠れている widget は pointer 入力を消費しない (#015)。
        if self.pointer_blocked_by_modal_popup() {
            return None;
        }
        let (px, py) = (*self.pending_double_click)?;
        if rect.contains(px, py) {
            *self.pending_double_click = None;
            Some((px, py))
        } else {
            None
        }
    }

    /// `rect` 内で発生した「double-click の 2 度目の press」を 1 度だけ消費する。
    ///
    /// `take_double_click_in_rect` の **press ベース** 版。 直前の click から
    /// `UiHost::set_double_click_threshold` (default 400ms / 5px) 内に再度 **press** され、
    /// かつ press 位置が `rect` 内なら `Some((x, y))` を返す。 戻り座標は press 時点の pointer
    /// 位置。 release を待たず press 即時に取れるので、「ダブルクリックのボタンを放さずに
    /// drag して note 長を決める」(Bitwig 流) の起点に使う。 release ベースの
    /// `take_double_click_in_rect` とは別 state を消費するので、両者は独立に共存できる。
    pub fn take_double_click_press_in_rect(&mut self, rect: Rect) -> Option<(f32, f32)> {
        // modal popup の下に隠れている widget は pointer 入力を消費しない (#015)。
        if self.pointer_blocked_by_modal_popup() {
            return None;
        }
        let (px, py) = (*self.pending_double_click_press)?;
        if rect.contains(px, py) {
            *self.pending_double_click_press = None;
            Some((px, py))
        } else {
            None
        }
    }

    /// `rect` 内で発生した「triple-click の 3 度目の press」を 1 度だけ消費する (閾値はダブルクリックと同じ)。
    /// ダブルクリックを取る API とは独立で、3 度目の press はダブルクリックには数えない。
    pub fn take_triple_click_press_in_rect(&mut self, rect: Rect) -> Option<(f32, f32)> {
        if self.pointer_blocked_by_modal_popup() {
            return None;
        }
        self.pending_triple_click_press.take_if(|p| rect.contains(p.0, p.1))
    }
}
