//! 左ボタンのダブルクリック / トリプルクリックの検出 (`UiHost` が毎フレーム 1 回回す)。
//!
//! 直前の click から閾値 (時間 / 距離) 内の press / release をダブルクリックとみなす。
//! press ベースは「ボタンを放さずにドラッグして長さを決める」操作の起点に使い、release ベースと
//! 独立に消費できる。**途中で閾値以上動いた press → release はドラッグなので、click に数えない** —
//! 数えると、ドラッグを終えてすぐ同じ場所をつかみ直しただけでダブルクリックになる。

use std::time::{Duration, Instant};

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

    pub(crate) fn update(&mut self, pointer: &PointerFrame) -> DoubleClicks {
        let now = Instant::now();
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
