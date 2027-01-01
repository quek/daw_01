//! ルーラーの操作 (再生位置 / ループ範囲) と、その印の描画。
//!
//! アレンジ・ピアノロール・クリップ編集面 (`view::clip_ruler`) の 3 つのルーラーが、同じ [`RulerDrag`] で操作を受ける。
//! グリッドへの吸着・掴み方・取りやめの規則はここだけにあり、widget は位置を渡して結果の拍を流すだけ。

use common::model::ClipKey;
use common::snap::{CLICK_SLOP_PX, SnapConfig, quantize_content_beat_in_window};
use daw_ui_core::Modifiers;
use daw_ui_core::widgets::heavy::HeavyCtx;
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect, RectCommand};

use super::release_rewind::{RewindAxes, accept_release_pos};
use crate::app::AppEvent;
use crate::event_launcher::LauncherEvent;

/// loop drag の sub-mode (どの端点を動かすか)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopDragKind {
    /// 既存 loop の start handle drag (end 固定)
    Start,
    /// 既存 loop の end handle drag (start 固定)
    End,
    /// 既存 loop 中央 drag (両端を同 delta で平行移動、 duration 維持)
    Middle,
    /// 新規 loop range の作成 (press 位置から drag 位置まで)
    NewRange,
}

/// ループ範囲のドラッグ。引いている間の予告と離したときの確定が、同じ [`compute_loop_drag_endpoints`] を通る。
#[derive(Clone, Copy, Debug)]
struct LoopDragSession {
    owner: LoopOwner,
    kind: LoopDragKind,
    anchor_loop: (f64, f64),
    anchor_press_beat: f64,
    /// 押した x (離したフレームに winit が位置を巻き戻したのを見分ける)。
    anchor_mouse_x: f32,
    last_mouse_x: f32,
    /// 離す前の `Alt` (離したフレームでは、先に離れていることがある)。
    last_alt: bool,
    /// クリックの遊びを越えて動かしたか (セルの帯は、動かさずに離せばホームを置くクリック)。
    moved: bool,
}

impl LoopDragSession {
    /// セルの帯を素で押して、まだ動かしていない = ホームを置くクリックかもしれない。
    fn is_click(&self) -> bool {
        matches!(self.owner, LoopOwner::Cell(_)) && self.kind != LoopDragKind::NewRange && !self.moved
    }
}

/// 帯の端を掴める半幅 (px)。
const LOOP_HANDLE_RADIUS_PX: f32 = 4.0;

/// ルーラーの矩形と、そこに映している拍の範囲、吸着の設定。
#[derive(Clone, Copy, Debug)]
pub struct RulerAxis {
    pub rect: Rect,
    pub start_beat: f64,
    pub len_beats: f64,
    pub snap: SnapConfig,
    /// 指せる拍の範囲 (`None` = 縛らない)。ルーラーの外まで引いても、左右の余白を押しても、ここまで。
    pub reach: Option<(f64, f64)>,
}

impl RulerAxis {
    fn px_per_beat(&self) -> f64 {
        f64::from(self.rect.w.max(1.0)) / self.len_beats.max(1e-6)
    }

    /// 吸着の粗さを決める横の倍率。
    #[allow(clippy::cast_possible_truncation)]
    fn zoom(&self) -> f32 {
        self.px_per_beat() as f32
    }

    #[allow(clippy::cast_possible_truncation)]
    fn x_of(&self, beat: f64) -> f32 {
        self.rect.x + ((beat - self.start_beat) * self.px_per_beat()) as f32
    }

    fn beat_at(&self, px: f32) -> f64 {
        let beat = self.start_beat + f64::from(px - self.rect.x) / self.px_per_beat();
        self.reach.map_or(beat, |(lo, hi)| beat.clamp(lo, hi.max(lo)))
    }

    fn snapped_beat(&self, px: f32, alt: bool) -> f64 {
        self.snap.snap_beat(self.beat_at(px), alt, self.zoom())
    }

    /// `px` がループの帯 `range` のどこを掴むか (帯の外・ルーラーの外は `None`)。
    #[must_use]
    pub fn band_at(&self, range: (f64, f64), px: f32) -> Option<LoopDragKind> {
        if px < self.rect.x || px >= self.rect.x + self.rect.w {
            return None;
        }
        let (start_x, end_x) = (self.x_of(range.0), self.x_of(range.1));
        // 短い loop (ズームアウト) では両端の当たりが重なる。近い端を掴み、同じ距離なら後に描いた End
        // ([`draw_loop_band`] の描画順、`daw_ui_core::NearestHit`)。
        let handle = [(LoopDragKind::Start, (px - start_x).abs()), (LoopDragKind::End, (px - end_x).abs())]
            .into_iter()
            .filter(|&(_, d)| d <= LOOP_HANDLE_RADIUS_PX)
            .collect::<daw_ui_core::NearestHit<_>>()
            .best();
        handle.map(|(kind, _)| kind).or_else(|| (px > start_x && px < end_x).then_some(LoopDragKind::Middle))
    }
}

/// ルーラーの帯が示すループの持ち主。掴み方と書き戻し先が変わる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopOwner {
    /// 曲のループ範囲。素のドラッグは再生位置、`Shift`+ドラッグで帯を掴む / 範囲を引き直す。
    Song,
    /// 開いているランチャーのセルのループ。素のドラッグで帯を掴み、`Shift`+ドラッグで引き直す。素のクリックと帯の外の
    /// ドラッグは、そのセルのホームを置く ([`RulerDrag::mark`])。
    Cell(ClipKey),
}

impl LoopOwner {
    /// 引き終えた範囲の書き戻し。
    #[must_use]
    pub fn commit_event(self, (start, end): (f64, f64)) -> AppEvent {
        match self {
            Self::Song => AppEvent::SetLoopRange { start, end },
            Self::Cell(cell) => AppEvent::Launcher(LauncherEvent::SetCellLoop { cell, start, end }),
        }
    }

    /// 範囲を置ける最初の拍 (曲に 0 より前は無い。セルは中身の頭より前へも出せる)。
    fn first_beat(self) -> f64 {
        match self {
            Self::Song => 0.0,
            Self::Cell(_) => f64::NEG_INFINITY,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum RulerSession {
    Seek {
        /// 最後に置いた拍。変わったときだけ置き直す (押したまま止めている間に、進む再生を引き戻し続けない)。
        sought: f64,
        /// 押す前の再生位置 (取りやめたらここへ戻す)。
        before: Option<f64>,
    },
    Loop(LoopDragSession),
    /// セルのホーム。再生位置と違い、置くのは離したとき (鳴っているセルを、引いている間に何度も撃ち直さない)。
    Mark { anchor_x: f32, last_x: f32, last_alt: bool },
}

/// ルーラーのドラッグ 1 つ (widget がフレームを跨いで持つ)。再生位置は動かしながら置き、ループ範囲は離したときに確定する。
/// どちらもグリッドに寄り、`Alt` を押している間は寄らない。
#[derive(Clone, Copy, Debug, Default)]
pub struct RulerDrag(Option<RulerSession>);

impl RulerDrag {
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.0.is_some()
    }

    /// 掴んでいる帯の場所。
    #[must_use]
    pub fn loop_kind(&self) -> Option<LoopDragKind> {
        match self.0 {
            Some(RulerSession::Loop(ld)) => Some(ld.kind),
            _ => None,
        }
    }

    /// ルーラーの `px` を押した。戻り値は再生位置を置く拍。`playhead` = 押す前の再生位置。
    pub fn press(
        &mut self,
        axis: &RulerAxis,
        owner: LoopOwner,
        loop_range: Option<(f64, f64)>,
        playhead: Option<f64>,
        px: f32,
        held: Modifiers,
    ) -> Option<f64> {
        let hit = || loop_range.and_then(|range| axis.band_at(range, px));
        let kind = match (owner, held.shift) {
            (LoopOwner::Song, false) => {
                let sought = axis.snapped_beat(px, held.alt).max(0.0);
                self.0 = Some(RulerSession::Seek { sought, before: playhead });
                return Some(sought);
            }
            (LoopOwner::Song, true) => hit().unwrap_or(LoopDragKind::NewRange),
            (LoopOwner::Cell(_), true) => LoopDragKind::NewRange,
            (LoopOwner::Cell(_), false) => match hit() {
                Some(kind) => kind,
                None => {
                    self.press_mark(px, held);
                    return None;
                }
            },
        };
        // 引き直しの始点は押した所で吸着させる。帯を掴んだときは、押した所からの動きを測るので生の拍。
        let anchor_press_beat =
            if kind == LoopDragKind::NewRange { axis.snapped_beat(px, held.alt).max(owner.first_beat()) } else { axis.beat_at(px) };
        self.0 = Some(RulerSession::Loop(LoopDragSession {
            owner,
            kind,
            anchor_loop: loop_range.unwrap_or((anchor_press_beat, anchor_press_beat)),
            anchor_press_beat,
            anchor_mouse_x: px,
            last_mouse_x: px,
            last_alt: held.alt,
            moved: false,
        }));
        None
    }

    /// セルのルーラーの `px` を、ホームを置くために押した。
    pub fn press_mark(&mut self, px: f32, held: Modifiers) {
        self.0 = Some(RulerSession::Mark { anchor_x: px, last_x: px, last_alt: held.alt });
    }

    /// 引いているセルのホーム (窓 `window` の中の拍)。引いている間の予告にも、離したフレームの確定にも使う。
    #[must_use]
    pub fn mark(&self, axis: &RulerAxis, window: (f64, f64)) -> Option<f64> {
        let (px, alt) = match self.0.as_ref()? {
            RulerSession::Mark { last_x, last_alt, .. } => (*last_x, *last_alt),
            RulerSession::Loop(ld) if ld.is_click() => (ld.anchor_mouse_x, ld.last_alt),
            _ => return None,
        };
        // 窓の終わりは鳴らない (ループなら頭と同じ所) ので、その手前まで。余りは、中身の拍へ足し戻しても丸めで消えない幅。
        let beat = axis.beat_at(px).clamp(window.0, (window.1 - 1e-6).max(window.0));
        Some(match axis.snap.beat_unit(axis.zoom()).filter(|_| !alt) {
            Some(unit) => {
                let line = quantize_content_beat_in_window(beat, 0.0, unit, window).max(window.0);
                // ループの頭は、グリッドの線の上に無くても寄れる。
                if beat - window.0 < (line - beat).abs() { window.0 } else { line }
            }
            None => beat,
        })
    }

    /// 引いている間と離したフレームに、ポインタの位置を渡す。戻り値は再生位置を置き直す拍 (変わったときだけ)。
    pub fn follow(&mut self, axis: &RulerAxis, px: f32, alt: bool, released: bool) -> Option<f64> {
        match self.0.as_mut()? {
            RulerSession::Seek { sought, .. } => {
                let next = axis.snapped_beat(px, alt).max(0.0);
                if released || (next - *sought).abs() <= 1e-6 {
                    return None;
                }
                *sought = next;
                Some(next)
            }
            RulerSession::Loop(ld) => {
                if accept_release_pos(released, RewindAxes::X { cur: px, anchor: ld.anchor_mouse_x }) {
                    ld.last_mouse_x = px;
                }
                // px ではなく拍で測る: 端で画面が送られると、ポインタが止まっていても帯は動く。
                let moved_px = (axis.beat_at(ld.last_mouse_x) - ld.anchor_press_beat).abs() * axis.px_per_beat();
                ld.moved |= moved_px >= f64::from(CLICK_SLOP_PX);
                if !released {
                    ld.last_alt = alt;
                }
                None
            }
            RulerSession::Mark { anchor_x, last_x, last_alt } => {
                if accept_release_pos(released, RewindAxes::X { cur: px, anchor: *anchor_x }) {
                    *last_x = px;
                }
                if !released {
                    *last_alt = alt;
                }
                None
            }
        }
    }

    /// 引いているループ範囲。引いている間の予告にも、離したフレームの確定にも使う。
    #[must_use]
    pub fn loop_range(&self, axis: &RulerAxis) -> Option<(f64, f64)> {
        let Some(RulerSession::Loop(ld)) = &self.0 else { return None };
        if ld.is_click() {
            return None;
        }
        Some(compute_loop_drag_endpoints(ld, axis.beat_at(ld.last_mouse_x), &axis.snap, axis.zoom()))
    }

    /// 途中で捨てる。`escaped` = `Esc` で取りやめた (戻り値の、押す前の再生位置へ戻す)。離したのを見られなかっただけなら、
    /// 離した所のまま。
    pub fn cancel(&mut self, escaped: bool) -> Option<f64> {
        match self.0.take()? {
            RulerSession::Seek { before, .. } => before.filter(|_| escaped),
            RulerSession::Loop(_) | RulerSession::Mark { .. } => None,
        }
    }
}

/// ループ範囲の帯と、両端の縦棒 (幅 `handle_w`)。帯はルーラーの中だけ、縦棒は端に半分掛かっていても描く。
pub fn draw_loop_band<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    axis: &RulerAxis,
    range: (f64, f64),
    band_color: Color,
    handle_color: Color,
    handle_w: f32,
) {
    let ruler = axis.rect;
    let (x0, x1) = (axis.x_of(range.0.min(range.1)), axis.x_of(range.0.max(range.1)));
    let band_x = x0.max(ruler.x);
    let band_w = (x1.min(ruler.x + ruler.w) - band_x).max(0.0);
    if band_w > 0.0 {
        push_filled_rect(hctx, Rect { x: band_x, w: band_w, ..ruler }, band_color);
    }
    let hw = handle_w * 0.5;
    for x in [x0, x1] {
        if x >= ruler.x - hw && x <= ruler.x + ruler.w + hw {
            push_filled_rect(hctx, Rect { x: x - hw, w: handle_w, ..ruler }, handle_color);
        }
    }
}

/// ホーム印 (r.md #121): Space が再生を始める位置を ruler の下辺に ▽ (下向き三角) で描く。
/// Live の insert marker と同じ役割。 プレイヘッド線と同じ色だが形が違うので見分けがつく。
///
/// 三角は線の primitive だけで描く (glyph は font 不在で不可視になる — `ui/CLAUDE.md`
/// の disclosure 罠)。 幅 [`HOME_MARKER_W`] / 高さ [`HOME_MARKER_H`] を 1px の水平線で
/// 下辺から積み上げる。 ruler の外 (view の左右) なら描かない。曲の先頭でも欠けないように、横は切り抜かない
/// (幅の半分は ruler の外へ出る)。
pub fn draw_home_marker<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    axis: &RulerAxis,
    beat: f64,
    color: Color,
) {
    let ruler = axis.rect;
    if ruler.h <= 0.0 || beat < axis.start_beat || beat > axis.start_beat + axis.len_beats {
        return;
    }
    let x = axis.x_of(beat).round();
    let h = HOME_MARKER_H.min(ruler.h);
    let bottom = ruler.y + ruler.h;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = h.max(1.0) as usize;
    let segments: Vec<LineSegment> = (0..rows)
        .map(|i| {
            // 下辺 (i = 0) が頂点、 上へ行くほど広がる。
            let t = (i as f32 + 0.5) / h;
            let half = HOME_MARKER_W * 0.5 * t;
            let y = bottom - i as f32 - 0.5;
            LineSegment { a: [x - half, y], b: [x + half, y], color }
        })
        .collect();
    hctx.push_lines(LineBatch {
        segments: segments.into(),
        line_width_px: 1.0,
        clip_rect: None,
    });
}

/// [`draw_home_marker`] の三角の幅 (px、 底辺)。
pub const HOME_MARKER_W: f32 = 10.0;
/// [`draw_home_marker`] の三角の高さ (px)。
pub const HOME_MARKER_H: f32 = 6.0;

fn push_filled_rect<M: ?Sized + 'static>(hctx: &mut HeavyCtx<'_, '_, M>, r: Rect, fill: Color) {
    hctx.push_rect(RectCommand {
        rect: r,
        fill,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [0.0; 4],
        clip_rect: None,
    });
}

/// drag 中 / release 時の `(start, end)` 計算 (snap 適用済)。
///
/// clip drag と同じ pattern (overlay と commit が必ず同一値で確定):
/// - **Start / End drag**: 掴んだ端を、押した所からの移動ぶん動かして grid に乗せる。反対の端は越えない。
/// - **Middle drag**: `anchor_loop.0` を grid に乗せた差分を両端に足す (長さは変わらない)。
/// - ↑ の 3 つは [`SnapConfig::snap_delta_at_pivot`] を通るので、クリックしただけでは動かない。
/// - **NewRange**: `anchor_press_beat` は [`RulerDrag::press`] が snap 済、 ここは cur_beat だけ
///   snap。 両端を独立に snap してから順序正規化。 duration 0 なら範囲なし。
/// - どれも [`LoopOwner::first_beat`] より前へは出ない (Middle は止まるだけで、縮まない)。
///
/// `last_alt = true` で snap 一時無効 (raw 通過、 `MoveClips` と同じ alt 直交 policy)。
fn compute_loop_drag_endpoints(
    ld: &LoopDragSession,
    cur_beat_raw: f64,
    snap: &SnapConfig,
    zoom_x_px_per_beat: f32,
) -> (f64, f64) {
    let alt = ld.last_alt;
    let (start, end) = ld.anchor_loop;
    let first = ld.owner.first_beat();
    let delta_of =
        |pivot: f64| snap.snap_delta_at_pivot(pivot, cur_beat_raw - ld.anchor_press_beat, alt, zoom_x_px_per_beat);
    match ld.kind {
        LoopDragKind::Start => ((start + delta_of(start)).max(first).min(end), end),
        LoopDragKind::End => (start, (end + delta_of(end)).max(start)),
        LoopDragKind::Middle => {
            let delta = delta_of(start).max(first - start);
            (start + delta, end + delta)
        }
        LoopDragKind::NewRange => {
            let other = snap.snap_beat(cur_beat_raw, alt, zoom_x_px_per_beat).max(first);
            (ld.anchor_press_beat.min(other), ld.anchor_press_beat.max(other))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::snap::SnapMode;

    fn snap_quarter_beat() -> SnapConfig {
        SnapConfig {
            mode: SnapMode::Straight { div: 4 },
            enabled: true,
            min_beat_unit: 1.0 / 128.0,
            time_sig: (4, 4),
        }
    }

    /// 拍 0〜8 を 400 px に映す (1 拍 = 50 px)。
    fn axis() -> RulerAxis {
        let rect = Rect { x: 0.0, y: 0.0, w: 400.0, h: 16.0 };
        RulerAxis { rect, start_beat: 0.0, len_beats: 8.0, snap: snap_quarter_beat(), reach: None }
    }

    /// `band_at`: start handle 上 (px 距離 < 4px) は `Start`。
    #[test]
    fn band_at_start_handle() {
        // range start=2.0 → x=100
        let hit = axis().band_at((2.0, 6.0), 100.0);
        assert_eq!(hit, Some(LoopDragKind::Start));
    }

    /// `band_at`: end handle 上 (px 距離 < 4px) は `End`。
    #[test]
    fn band_at_end_handle() {
        // range end=6.0 → x=300
        let hit = axis().band_at((2.0, 6.0), 300.0);
        assert_eq!(hit, Some(LoopDragKind::End));
    }

    /// `band_at`: 中央帯 (start_x < px < end_x、 handle 外) は `Middle`。
    #[test]
    fn band_at_middle() {
        let hit = axis().band_at((2.0, 6.0), 200.0);
        assert_eq!(hit, Some(LoopDragKind::Middle));
    }

    /// ズームアウトで loop が数 px になり両端の当たり (±4px) が重なると、**近い端**を掴む
    /// (先に判定する Start ではない)。同じ距離なら後に描いた End。
    #[test]
    fn band_at_overlapping_handles_pick_the_nearer_edge() {
        // 1 beat = 50 px。range 2.0..2.1 → start_x = 100 / end_x = 105。
        let hit = |px: f32| axis().band_at((2.0, 2.1), px);
        assert_eq!(hit(101.0), Some(LoopDragKind::Start), "Start に 1px / End に 4px");
        assert_eq!(hit(104.0), Some(LoopDragKind::End), "Start に 4px / End に 1px");
        assert_eq!(hit(102.5), Some(LoopDragKind::End), "同じ距離は後に描いた End");
    }

    /// `band_at`: 範囲外 (end_x より右) は `None`。
    #[test]
    fn band_at_outside() {
        let hit = axis().band_at((2.0, 6.0), 380.0);
        assert_eq!(hit, None);
    }

    /// `compute_loop_drag_endpoints` の Start drag は moving 端点を grid に snap、 fixed 端点は不変。
    #[test]
    fn loop_endpoints_start_drag_snaps_moving_endpoint() {
        let ld = LoopDragSession {
            owner: LoopOwner::Song,
            kind: LoopDragKind::Start,
            anchor_loop: (4.0, 12.0),
            anchor_press_beat: 4.0,
            anchor_mouse_x: 0.0,
            last_mouse_x: 0.0,
            last_alt: false, moved: true,
        };
        let snap = snap_quarter_beat();
        let (s, e) = compute_loop_drag_endpoints(&ld, 1.7, &snap, 50.0);
        assert!((s - 2.0).abs() < 1e-6, "Start drag で raw 1.7 → snap 2.0: got {s}");
        assert!((e - 12.0).abs() < 1e-6, "End は不変 12.0: got {e}");
    }

    /// End drag は end 端点を grid に snap、 start 端点は不変。
    #[test]
    fn loop_endpoints_end_drag_snaps_moving_endpoint() {
        let ld = LoopDragSession {
            owner: LoopOwner::Song,
            kind: LoopDragKind::End,
            anchor_loop: (4.0, 12.0),
            anchor_press_beat: 12.0,
            anchor_mouse_x: 0.0,
            last_mouse_x: 0.0,
            last_alt: false, moved: true,
        };
        let snap = snap_quarter_beat();
        let (s, e) = compute_loop_drag_endpoints(&ld, 13.4, &snap, 50.0);
        assert!((s - 4.0).abs() < 1e-6, "Start は不変 4.0: got {s}");
        assert!((e - 13.0).abs() < 1e-6, "End drag で raw 13.4 → snap 13.0: got {e}");
    }

    /// Middle drag は両端点を同 delta で平行移動 (duration 維持)、 delta は anchor_loop.0 が
    /// grid に着地するよう計算 (Cubase Move 流の絶対位置 snap)。
    #[test]
    fn loop_endpoints_middle_drag_preserves_duration_with_snap() {
        let ld = LoopDragSession {
            owner: LoopOwner::Song,
            kind: LoopDragKind::Middle,
            anchor_loop: (4.0, 12.0),
            anchor_press_beat: 6.0,
            anchor_mouse_x: 0.0,
            last_mouse_x: 0.0,
            last_alt: false, moved: true,
        };
        let snap = snap_quarter_beat();
        let (s, e) = compute_loop_drag_endpoints(&ld, 7.7, &snap, 50.0);
        assert!((s - 6.0).abs() < 1e-6, "Middle drag で start は snap 6.0: got {s}");
        assert!((e - 14.0).abs() < 1e-6, "Middle drag で end も同 delta 移動 14.0: got {e}");
        assert!(
            ((e - s) - 8.0).abs() < 1e-6,
            "duration 8.0 維持: got {}",
            e - s
        );
    }

    /// 曲の先頭より左へは出ず、そこで止まる (長さは変わらない)。セルは中身の頭より前へも出せる。
    #[test]
    fn a_moved_loop_stops_at_the_song_head_without_shrinking() {
        let cell = LoopOwner::Cell(ClipKey { track_id: 1, clip_id: 1 });
        for (owner, want) in [(LoopOwner::Song, (0.0, 4.0)), (cell, (-2.0, 2.0))] {
            let ld = LoopDragSession {
                owner,
                kind: LoopDragKind::Middle,
                anchor_loop: (1.0, 5.0),
                anchor_press_beat: 4.0,
                anchor_mouse_x: 0.0,
                last_mouse_x: 0.0,
                last_alt: false, moved: true,
            };
            assert_eq!(compute_loop_drag_endpoints(&ld, 1.0, &snap_quarter_beat(), 50.0), want, "{owner:?}");
        }
    }

    /// NewRange は anchor_press_beat は press 時 snap 済前提、 helper は cur_beat だけ snap。
    /// 両端を順序 (min, max) で正規化。
    #[test]
    fn loop_endpoints_newrange_snaps_both_endpoints() {
        let ld = LoopDragSession {
            owner: LoopOwner::Song,
            kind: LoopDragKind::NewRange,
            anchor_loop: (2.0, 2.0),
            anchor_press_beat: 2.0,
            anchor_mouse_x: 0.0,
            last_mouse_x: 0.0,
            last_alt: false, moved: true,
        };
        let snap = snap_quarter_beat();
        let (s, e) = compute_loop_drag_endpoints(&ld, 9.4, &snap, 50.0);
        assert!((s - 2.0).abs() < 1e-6, "NewRange start = anchor_press 2.0: got {s}");
        assert!((e - 9.0).abs() < 1e-6, "NewRange end = snap(9.4) = 9.0: got {e}");
    }

    /// NewRange で cur_beat < anchor_press_beat の場合、 (min, max) 順序で正規化される。
    #[test]
    fn loop_endpoints_newrange_normalizes_reversed_drag() {
        let ld = LoopDragSession {
            owner: LoopOwner::Song,
            kind: LoopDragKind::NewRange,
            anchor_loop: (8.0, 8.0),
            anchor_press_beat: 8.0,
            anchor_mouse_x: 0.0,
            last_mouse_x: 0.0,
            last_alt: false, moved: true,
        };
        let snap = snap_quarter_beat();
        // cur_beat raw = 3.3 → snap → 3.0、 anchor_press = 8.0 → (min=3.0, max=8.0)
        let (s, e) = compute_loop_drag_endpoints(&ld, 3.3, &snap, 50.0);
        assert!((s - 3.0).abs() < 1e-6, "NewRange (逆 drag) で start = min(8, 3) = 3.0: got {s}");
        assert!((e - 8.0).abs() < 1e-6, "NewRange (逆 drag) で end = max(8, 3) = 8.0: got {e}");
    }

    /// Alt 押下で snap 一時無効、 raw 値が pass-through される。
    #[test]
    fn loop_endpoints_alt_disables_snap() {
        let ld = LoopDragSession {
            owner: LoopOwner::Song,
            kind: LoopDragKind::Start,
            anchor_loop: (4.0, 12.0),
            anchor_press_beat: 4.0,
            anchor_mouse_x: 0.0,
            last_mouse_x: 0.0,
            last_alt: true, moved: true,
        };
        let snap = snap_quarter_beat();
        let (s, _e) = compute_loop_drag_endpoints(&ld, 1.7, &snap, 50.0);
        assert!((s - 1.7).abs() < 1e-6, "Alt 押下で raw 1.7 が pass-through: got {s}");
    }

    /// 格子に乗っていない端は、クリックしただけでは動かない。
    #[test]
    fn a_click_on_an_off_grid_loop_edge_does_not_move_it() {
        let snap = snap_quarter_beat();
        for (kind, press) in [(LoopDragKind::Start, 4.1), (LoopDragKind::End, 12.4), (LoopDragKind::Middle, 8.0)] {
            let ld = LoopDragSession {
                owner: LoopOwner::Song,
                kind,
                anchor_loop: (4.1, 12.4),
                anchor_press_beat: press,
                anchor_mouse_x: 0.0,
                last_mouse_x: 0.0,
                last_alt: false, moved: true,
            };
            // 50 px/拍なので 0.04 拍 = 2 px の手ぶれ。
            assert_eq!(compute_loop_drag_endpoints(&ld, press + 0.04, &snap, 50.0), (4.1, 12.4), "{kind:?}");
        }
    }

    /// snap OFF (caller が `SnapConfig::OFF` を渡した場合) でも raw 値が通る (既存 non-snap caller 互換)。
    #[test]
    fn loop_endpoints_snap_off_returns_raw() {
        let ld = LoopDragSession {
            owner: LoopOwner::Song,
            kind: LoopDragKind::Start,
            anchor_loop: (4.0, 12.0),
            anchor_press_beat: 4.0,
            anchor_mouse_x: 0.0,
            last_mouse_x: 0.0,
            last_alt: false, moved: true,
        };
        let (s, e) = compute_loop_drag_endpoints(&ld, 2.345, &SnapConfig::OFF, 50.0);
        assert!((s - 2.345).abs() < 1e-6, "snap OFF で raw 通過: got {s}");
        assert!((e - 12.0).abs() < 1e-6, "End は不変: got {e}");
    }
}
