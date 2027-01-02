//! ドラッグ端オートスクロール (edge auto-scroll)。
//!
//! arrangement / piano_roll などの drag 中、ポインタが表示領域の**内側**の端の帯 ([`ZONE_PX`]) に入ったとき、そのフレームで
//! view が動くべき content px を軸ごとに返す。
//!
//! **端に [`DWELL`] とどまるまでは流さない** — 端ぎりぎりに置いて離すだけのドラッグで、画面が動かないように。そこから
//! [`RAMP`] かけて、端への近さに比例した速さ (端で [`MAX_SPEED`]) まで上げる。帯から出たら数え直す。速さは時間で決まり、
//! 画面の更新の頻度に依らない。
//!
//! **領域の外に出たら 0** — 隣のペイン (アレンジの左のランチャー帯、ピアノロールの鍵盤列) へ drag を持ち出した瞬間に
//! 端スクロールが暴走しないため。帯は領域の内側にしか無い、が唯一のルール (外側に速度を残すと「持ち出し先で静止しても
//! 巻き戻り続ける」)。
//!
//! widget 側は戻り値を使って scroll を emit し、相対 delta で対象位置を決める drag は同 px ぶん anchor を逆方向に shift して
//! 「掴んでいる対象がカーソルに追従」 を実現する (= tldraw / 実 DAW 共通の「delta は content space」)。絶対 px→beat で
//! 毎フレーム再解決する drag (ruler の loop/playhead) や、live な行 top から再解決する drag (track 並べ替え) は anchor shift
//! 不要で自動追従する。

use std::time::{Duration, Instant};

use daw_ui_renderer::Rect;

use crate::Ui;

/// 流し始める「ドラッグ開始 (press) からの最小移動量」(px)。これ未満は click-and-hold (= 単なるクリック) とみなす。端近くの
/// clip / note をクリックしただけで view が飛ぶのを防ぐ。drag の short-click 化閾値 (4px) と同値。
const ACTIVATE_PX: f32 = 4.0;
/// 端からの帯の幅 (px)。
const ZONE_PX: f32 = 12.0;
/// 帯に入ってから流し始めるまで。
const DWELL: Duration = Duration::from_millis(250);
/// 流し始めてから、いちばん速くなるまで。
const RAMP: Duration = Duration::from_millis(300);
/// 領域の端ちょうどでの速さ (content px / 秒)。
const MAX_SPEED: f32 = 1080.0;
/// 1 フレームで進める時間の上限。描画が詰まった後に、画面が跳ばないように。
const MAX_STEP: Duration = Duration::from_millis(50);

/// 端の帯にとどまっている間の、1 軸ぶんの記録。
#[derive(Clone, Copy)]
struct Hover {
    /// どちらの端か (`-1.0` / `1.0`)。
    side: f32,
    since: Instant,
    last: Instant,
    /// このフレームも帯に居るか。
    seen: bool,
}

/// 端の帯にとどまった時間 (横 / 縦)。ポインタは 1 つなので `UiHost` が 1 つだけ持つ。
#[derive(Default)]
pub(crate) struct EdgeHover([Option<Hover>; 2]);

impl EdgeHover {
    /// フレームの頭で呼ぶ。前のフレームで帯に居なかった (ドラッグが終わった・別の所へ移った) 軸は数え直す。
    pub(crate) fn next_frame(&mut self) {
        for slot in &mut self.0 {
            *slot = slot.filter(|h| h.seen).map(|h| Hover { seen: false, ..h });
        }
    }

    /// 端への近さ `near` ([`nearness`]) の軸 `axis` が、このフレームで動く px。
    fn step(&mut self, axis: usize, near: f32, now: Instant) -> f32 {
        if near == 0.0 {
            self.0[axis] = None;
            return 0.0;
        }
        let side = near.signum();
        #[allow(clippy::float_cmp)]
        let hover = self.0[axis].filter(|h| h.side == side).unwrap_or(Hover { side, since: now, last: now, seen: true });
        self.0[axis] = Some(Hover { last: now, seen: true, ..hover });
        let flowing = now.saturating_duration_since(hover.since).saturating_sub(DWELL);
        let ramp = (flowing.as_secs_f32() / RAMP.as_secs_f32()).min(1.0);
        near * MAX_SPEED * ramp * ramp * now.saturating_duration_since(hover.last).min(MAX_STEP).as_secs_f32()
    }
}

/// 1 軸ぶんの端への近さ。`lo` = rect 左/上端、`hi` = rect 右/下端。`-1.0` = lo の端ちょうど、`1.0` = hi の端ちょうど、
/// 帯の境界と中央は 0。
fn axis_nearness(p: f32, lo: f32, hi: f32) -> f32 {
    // 領域幅の半分で頭打ち (狭パネルで両端の帯が重なり中央が一方向へ張り付くのを防ぐ + div-by-zero 回避)。
    let zone = ZONE_PX.clamp(1.0, ((hi - lo) * 0.5).max(1.0));
    if p < lo + zone {
        -((lo + zone - p) / zone).min(1.0)
    } else if p > hi - zone {
        ((p - hi + zone) / zone).min(1.0)
    } else {
        0.0
    }
}

/// 軸ごとの端への近さ。`pos == None` / `rect` の外は 0。
fn nearness(pos: Option<(f32, f32)>, rect: Rect) -> [f32; 2] {
    // 領域外は両軸 0 (端は含む)。片軸だけ外れていても、もう片方の軸も止める:
    // ランチャー帯へ持ち出した drag が縦方向にだけ流れ続けるのも同じ暴走。
    let inside = |&(x, y): &(f32, f32)| x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h;
    pos.filter(inside).map_or([0.0; 2], |(x, y)| {
        [axis_nearness(x, rect.x, rect.x + rect.w), axis_nearness(y, rect.y, rect.y + rect.h)]
    })
}

/// `press` で押してから `pos` まで引いている drag の [`nearness`]。[`ACTIVATE_PX`] 動くまでは 0。
///
/// 数えるのは、**その端の側へ動かした**軸だけ — 端の帯の中で押した対象を縦へ引いたとき、横へ流れ始めないように。端まで
/// [`ACTIVATE_PX`] 無い所で押したら、端まで動かせば足りる (端に接したハンドルも引ける)。
fn drag_nearness(press: Option<(f32, f32)>, pos: Option<(f32, f32)>, rect: Rect) -> [f32; 2] {
    let Some((from, to)) = press.zip(pos).filter(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1) >= ACTIVATE_PX) else {
        return [0.0; 2];
    };
    let [x, y] = nearness(pos, rect);
    let toward = |near: f32, from: f32, to: f32, (lo, hi): (f32, f32)| {
        let (moved, room) = if near < 0.0 { (from - to, from - lo) } else { (to - from, hi - from) };
        if moved > 0.0 && moved >= room.min(ACTIVATE_PX) { near } else { 0.0 }
    };
    [toward(x, from.0, to.0, (rect.x, rect.x + rect.w)), toward(y, from.1, to.1, (rect.y, rect.y + rect.h))]
}

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// `press` で押してから `pos` まで引いている drag で、このフレームに view が動くべき content px。`+x` = 右端側 (横 view を
    /// 奥 = 後ろの拍へ)、`+y` = 下端側 (縦下方向)。`axis_x` / `axis_y` が false の軸は 0。drag の間は毎フレーム呼ぶ
    /// (呼ばなかったフレームで、とどまった時間を数え直す)。
    pub fn drag_edge_scroll(
        &mut self,
        press: Option<(f32, f32)>,
        pos: Option<(f32, f32)>,
        rect: Rect,
        axis_x: bool,
        axis_y: bool,
    ) -> (f32, f32) {
        let [x, y] = drag_nearness(press, pos, rect);
        self.flow([if axis_x { x } else { 0.0 }, if axis_y { y } else { 0.0 }])
    }

    /// [`Self::drag_edge_scroll`] の、押した所がこの画面に無い drag (別のタブから運んできた物) 用。両軸。
    pub fn carried_edge_scroll(&mut self, pos: Option<(f32, f32)>, rect: Rect) -> (f32, f32) {
        self.flow(nearness(pos, rect))
    }

    fn flow(&mut self, [x, y]: [f32; 2]) -> (f32, f32) {
        if x != 0.0 || y != 0.0 {
            // ポインタが止まっていても、とどまった時間を数え続ける。
            self.request_redraw();
        }
        (self.edge_hover.step(0, x, self.now), self.edge_hover.step(1, y, self.now))
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect { x: 100.0, y: 50.0, w: 400.0, h: 300.0 }
    }

    /// 左端の帯で押して縦や右へ引いても、横へ流れない。左へ引けば流れる。
    #[test]
    fn 押した所から端の側へ引いた軸だけが流れる() {
        let run = |from, to| drag_nearness(Some(from), Some(to), rect())[0];
        for still in [(110.0, 230.0), (108.0, 200.0), (116.0, 200.0)] {
            assert_eq!(run((110.0, 200.0), still), 0.0, "{still:?}");
        }
        assert!(run((110.0, 200.0), (104.0, 230.0)) < 0.0);
        // 端まで 4px 無い所で押したときは、端まで引けば流れる。
        assert!(run((102.0, 200.0), (100.0, 210.0)) < 0.0);
    }

    #[test]
    fn 端への近さは帯の中だけで線形に増える() {
        for (pos, want) in [
            ((300.0, 200.0), [0.0, 0.0]),
            ((500.0, 200.0), [1.0, 0.0]),
            ((100.0, 200.0), [-1.0, 0.0]),
            ((300.0, 350.0), [0.0, 1.0]),
            ((300.0, 50.0), [0.0, -1.0]),
            ((500.0, 350.0), [1.0, 1.0]),
            ((494.0, 200.0), [0.5, 0.0]),
            ((488.0, 200.0), [0.0, 0.0]),
        ] {
            assert_eq!(nearness(Some(pos), rect()), want, "{pos:?}");
        }
        assert_eq!(nearness(None, rect()), [0.0; 2]);
    }

    /// 領域の外は両軸 0。アレンジの lanes から左のランチャー帯へ clip を持ち出したとき、
    /// 旧実装 (外側でも max で頭打ち) は帯の上で静止しても拍 0 まで巻き戻り続けた。
    #[test]
    fn 領域外はゼロ() {
        for pos in [(99.0, 200.0), (0.0, 200.0), (600.0, 200.0), (300.0, 0.0), (300.0, 400.0), (600.0, 400.0)] {
            assert_eq!(nearness(Some(pos), rect()), [0.0; 2], "{pos:?}");
        }
    }

    /// `near` に `ms` とどまり、`hz` で描いたときに流れた px。
    fn stay(hover: &mut EdgeHover, from: Instant, near: f32, ms: u32, hz: u32) -> f32 {
        let frames = ms * hz / 1000;
        (0..=frames)
            .map(|i| {
                hover.next_frame();
                hover.step(0, near, from + Duration::from_secs(1) * i / hz)
            })
            .sum()
    }

    #[test]
    fn とどまるまで流れず_速さは画面の更新の頻度に依らない() {
        let t = Instant::now();
        assert_eq!(stay(&mut EdgeHover::default(), t, 1.0, 240, 60), 0.0);
        let [slow, fast] = [60, 240].map(|hz| stay(&mut EdgeHover::default(), t, 1.0, 1_000, hz));
        // 加速の間 (300ms) は 1/3、残りの 450ms は最大の速さ。
        let want = MAX_SPEED * (0.3 / 3.0 + 0.45);
        for px in [slow, fast] {
            assert!((px - want).abs() < want * 0.03, "{px} / {want}");
        }
    }

    #[test]
    fn 帯から出るか_反対の端へ移るか_ドラッグが途切れたら数え直す() {
        let t = Instant::now();
        let later = t + Duration::from_secs(2);
        let warmed = || {
            let mut hover = EdgeHover::default();
            assert!(stay(&mut hover, t, 1.0, 1_000, 60) > 0.0);
            hover.next_frame();
            hover
        };
        // 帯から出た。
        let mut hover = warmed();
        hover.step(0, 0.0, later);
        assert_eq!(stay(&mut hover, later, 1.0, 200, 60), 0.0);
        // 反対の端へ移った。
        assert_eq!(stay(&mut warmed(), later, -1.0, 200, 60), 0.0);
        // 1 フレーム呼ばれなかった。
        let mut hover = warmed();
        hover.next_frame();
        assert_eq!(stay(&mut hover, later, 1.0, 200, 60), 0.0);
    }
}
