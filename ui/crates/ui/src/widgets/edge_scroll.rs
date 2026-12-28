//! ドラッグ端オートスクロール (edge auto-scroll) の純粋ロジック。
//!
//! arrangement / piano_roll の drag 中、ポインタが表示領域の**内側**の端 hot-zone に入ったとき、その
//! frame で view が動くべき content px を軸ごとに返す。速度は zone 内の近接度に線形比例 (zone 境界で
//! 0、端で `max_speed_px`)。**領域の外に出たら 0** — 隣のペイン (アレンジの左のランチャー帯、
//! ピアノロールの鍵盤列) へ drag を持ち出した瞬間に端スクロールが暴走しないため。hot-zone は
//! 領域の内側にしか無い、が唯一のルール (外側に速度を残すと「持ち出し先で静止しても巻き戻り続ける」)。
//!
//! widget 側はこの関数の戻り値を使って scroll を emit し、相対 delta で対象位置を決める drag は
//! 同 px ぶん anchor を逆方向に shift して「掴んでいる対象がカーソルに追従」 を実現する
//! (= tldraw / 実 DAW 共通の「delta は content space」)。絶対 px→beat で毎フレーム再解決する drag
//! (ruler の loop/playhead) や、live な行 top から再解決する drag (track 並べ替え) は anchor shift
//! 不要で自動追従する。

use daw_ui_renderer::Rect;

/// edge auto-scroll を発火させる「ドラッグ開始 (press) からの最小移動量」(px)。これ未満は
/// click-and-hold (= 単なるクリック) とみなしスクロールしない。実 DAW は「ドラッグして初めて」
/// 端スクロールする (静止クリックでは動かない) ので、端近くの clip / note をクリックしただけで
/// view が飛ぶのを防ぐ。drag の short-click 化閾値 (4px) と同値。
pub const ACTIVATE_PX: f32 = 4.0;

/// 端オートスクロールの設定。
#[derive(Clone, Copy, Debug)]
pub struct EdgeScrollCfg {
    /// 端からの hot-zone 幅 (px)。ポインタがこの帯に入ると発火する。
    pub zone_px: f32,
    /// 端 (zone 最外) での 1 frame あたり content スクロール量 (px)。zone 境界では 0。
    pub max_speed_px: f32,
}

impl Default for EdgeScrollCfg {
    fn default() -> Self {
        Self { zone_px: 28.0, max_speed_px: 18.0 }
    }
}

/// 1 軸ぶんの端スクロール量を返す。`lo` = rect 左/上端、`hi` = rect 右/下端。
/// 戻り `< 0` で lo 方向 (view を手前へ)、`> 0` で hi 方向 (view を奥へ)。zone 外は 0。
fn axis_delta(p: f32, lo: f32, hi: f32, cfg: EdgeScrollCfg) -> f32 {
    // 領域幅の半分で zone を頭打ち (狭パネルで両端 zone が重なり中央が一方向へ張り付くのを防ぐ +
    // div-by-zero 回避)。下限 1px で常に > 0。
    let zone = cfg.zone_px.clamp(1.0, ((hi - lo) * 0.5).max(1.0));
    let near_lo = lo + zone;
    let near_hi = hi - zone;
    if p < near_lo {
        // lo 端に近いほど速い (p == lo で 1.0、p == near_lo で 0)。zone より外は 1.0 で頭打ち。
        -((near_lo - p) / zone).clamp(0.0, 1.0) * cfg.max_speed_px
    } else if p > near_hi {
        ((p - near_hi) / zone).clamp(0.0, 1.0) * cfg.max_speed_px
    } else {
        0.0
    }
}

/// ポインタ `pos` が `rect` の内側の端 hot-zone に入っているとき、その frame で view が動くべき
/// content px を軸ごとに返す。`+dx` = 右端側 (横 view を奥 = 後ろの拍へ)、`+dy` = 下端側 (縦下方向)。
/// `pos == None` / `rect` の外 / zone 外 / 軸 disable は 0。
pub fn edge_scroll_delta(
    pos: Option<(f32, f32)>,
    rect: Rect,
    cfg: EdgeScrollCfg,
    axis_x: bool,
    axis_y: bool,
) -> (f32, f32) {
    let Some((px, py)) = pos else {
        return (0.0, 0.0);
    };
    // 領域外は両軸 0 (端は含む)。片軸だけ外れていても、もう片方の軸も止める:
    // ランチャー帯へ持ち出した drag が縦方向にだけ流れ続けるのも同じ暴走。
    if px < rect.x || px > rect.x + rect.w || py < rect.y || py > rect.y + rect.h {
        return (0.0, 0.0);
    }
    let dx = if axis_x { axis_delta(px, rect.x, rect.x + rect.w, cfg) } else { 0.0 };
    let dy = if axis_y { axis_delta(py, rect.y, rect.y + rect.h, cfg) } else { 0.0 };
    (dx, dy)
}

/// `press` で押してから `pos` まで引いている drag の [`edge_scroll_delta`]。[`ACTIVATE_PX`] 動くまでは 0。
///
/// 両軸に動く drag では、**その端の側へ動かした**軸だけを流す — 端の帯の中で押した対象を縦へだけ引いたとき、横へ
/// 流れ始めないように。1 軸だけの drag は、端に接した対象を掴むとそれ以上端の側へ動かせないので、動いていれば流す。
#[must_use]
pub fn drag_edge_scroll(
    press: Option<(f32, f32)>,
    pos: Option<(f32, f32)>,
    rect: Rect,
    cfg: EdgeScrollCfg,
    axis_x: bool,
    axis_y: bool,
) -> (f32, f32) {
    let Some((from, to)) = press.zip(pos).filter(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1) >= ACTIVATE_PX) else {
        return (0.0, 0.0);
    };
    let (dx, dy) = edge_scroll_delta(pos, rect, cfg, axis_x, axis_y);
    if !(axis_x && axis_y) {
        return (dx, dy);
    }
    let toward = |d: f32, from: f32, to: f32, (lo, hi): (f32, f32)| {
        let (moved, room) = if d < 0.0 { (from - to, from - lo) } else { (to - from, hi - from) };
        if moved > 0.0 && moved >= room.min(ACTIVATE_PX) { d } else { 0.0 }
    };
    (toward(dx, from.0, to.0, (rect.x, rect.x + rect.w)), toward(dy, from.1, to.1, (rect.y, rect.y + rect.h)))
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect { x: 100.0, y: 50.0, w: 400.0, h: 300.0 }
    }

    fn cfg() -> EdgeScrollCfg {
        EdgeScrollCfg { zone_px: 20.0, max_speed_px: 10.0 }
    }

    #[test]
    fn 中央_は_両軸ゼロ() {
        let (dx, dy) = edge_scroll_delta(Some((300.0, 200.0)), rect(), cfg(), true, true);
        assert_eq!(dx, 0.0);
        assert_eq!(dy, 0.0);
    }

    /// 左端の帯で押して縦へ引いても、両軸の drag は横へ流れない。左へ引けば流れる。横だけの drag は動けば流れる。
    #[test]
    fn 押した所から端の側へ引いた軸だけが流れる() {
        let press = Some((110.0, 200.0));
        let run = |to, both| drag_edge_scroll(press, Some(to), rect(), cfg(), true, both).0;
        assert_eq!((run((110.0, 230.0), true), run((108.0, 200.0), false)), (0.0, 0.0));
        assert!(run((104.0, 230.0), true) < 0.0 && run((110.0, 230.0), false) < 0.0);
        // 端まで 4px 無い所で押したときは、端まで引けば流れる。
        assert!(drag_edge_scroll(Some((102.0, 200.0)), Some((100.0, 210.0)), rect(), cfg(), true, true).0 < 0.0);
    }

    #[test]
    fn pos_none_はゼロ() {
        let (dx, dy) = edge_scroll_delta(None, rect(), cfg(), true, true);
        assert_eq!(dx, 0.0);
        assert_eq!(dy, 0.0);
    }

    #[test]
    fn 各端の符号と頭打ち() {
        let c = cfg();
        let r = rect();
        // 右端 (x=500) ちょうど = +max。
        let (dx, _) = edge_scroll_delta(Some((500.0, 200.0)), r, c, true, true);
        assert_eq!(dx, 10.0);
        // 左端 (x=100) ちょうど = -max。
        let (dx, _) = edge_scroll_delta(Some((100.0, 200.0)), r, c, true, true);
        assert_eq!(dx, -10.0);
        // 下端 (y=350) ちょうど = +max。
        let (_, dy) = edge_scroll_delta(Some((300.0, 350.0)), r, c, true, true);
        assert_eq!(dy, 10.0);
        // 上端 (y=50) ちょうど = -max。
        let (_, dy) = edge_scroll_delta(Some((300.0, 50.0)), r, c, true, true);
        assert_eq!(dy, -10.0);
    }

    /// 領域の外は両軸 0。アレンジの lanes から左のランチャー帯へ clip を持ち出したとき、
    /// 旧実装 (外側でも max で頭打ち) は帯の上で静止しても拍 0 まで巻き戻り続けた。
    #[test]
    fn 領域外はゼロ() {
        let c = cfg();
        let r = rect();
        // 左の外 (ランチャー帯 / 鍵盤列の位置)。
        assert_eq!(edge_scroll_delta(Some((99.0, 200.0)), r, c, true, true), (0.0, 0.0));
        assert_eq!(edge_scroll_delta(Some((0.0, 200.0)), r, c, true, true), (0.0, 0.0));
        // 右 / 上 / 下の外も同じ。
        assert_eq!(edge_scroll_delta(Some((600.0, 200.0)), r, c, true, true), (0.0, 0.0));
        assert_eq!(edge_scroll_delta(Some((300.0, 0.0)), r, c, true, true), (0.0, 0.0));
        assert_eq!(edge_scroll_delta(Some((300.0, 400.0)), r, c, true, true), (0.0, 0.0));
        // 片軸だけ外れていても、内側の軸も止まる (右下隅の外)。
        assert_eq!(edge_scroll_delta(Some((600.0, 400.0)), r, c, true, true), (0.0, 0.0));
    }

    #[test]
    fn 近接ランプは線形() {
        let c = cfg(); // zone=20, max=10
        let r = rect(); // 右端 x=500、near_hi=480
        // px=490 → (490-480)/20 = 0.5 → 5.0
        let (dx, _) = edge_scroll_delta(Some((490.0, 200.0)), r, c, true, false);
        assert_eq!(dx, 5.0);
        // px=485 → 0.25 → 2.5
        let (dx, _) = edge_scroll_delta(Some((485.0, 200.0)), r, c, true, false);
        assert_eq!(dx, 2.5);
        // ちょうど near_hi=480 → 0 (zone 内側境界)
        let (dx, _) = edge_scroll_delta(Some((480.0, 200.0)), r, c, true, false);
        assert_eq!(dx, 0.0);
    }

    #[test]
    fn 軸ディスエーブルで片軸のみ() {
        let c = cfg();
        let r = rect();
        // 右下隅 (領域の端ちょうど)。axis_x のみ有効。
        let (dx, dy) = edge_scroll_delta(Some((500.0, 350.0)), r, c, true, false);
        assert_eq!(dx, 10.0);
        assert_eq!(dy, 0.0);
        // axis_y のみ有効。
        let (dx, dy) = edge_scroll_delta(Some((500.0, 350.0)), r, c, false, true);
        assert_eq!(dx, 0.0);
        assert_eq!(dy, 10.0);
    }

    #[test]
    fn 両端同時_右下隅は両正() {
        let c = cfg();
        let r = rect();
        let (dx, dy) = edge_scroll_delta(Some((500.0, 350.0)), r, c, true, true);
        assert_eq!(dx, 10.0);
        assert_eq!(dy, 10.0);
    }
}
