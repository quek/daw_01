//! `scroll_area` widget — overflow をクリップし scrollbar + wheel/drag scroll を提供する。
//! scrollbar の操作 (thumb のドラッグ / 溝の press でページ送り / Shift+press でその位置へ) は [`BarGrab`]。
//!
//! M7 Phase 22 (基本 widget 拡張)。`Ui::with_clip_rect` + `Ui::take_scroll_in_rect` の上に組む。
//!
//! # 使い方
//!
//! ```ignore
//! ui.scroll_area("track_list", area, (area.w, total_track_height_px), |ui, offset| {
//!     for (i, track) in tracks.iter().enumerate() {
//!         let y = area.y - offset.1 + (i as f32) * TRACK_H;
//!         ui.button_at(("track", i), &track.name, Rect { x: area.x, y, w: area.w, h: TRACK_H }, ..);
//!     }
//! });
//! ```
//!
//! 内側の widget は `offset` を引いて配置する (`y = area.y - offset.1 + i * TRACK_H`)。
//! library 側は `with_clip_rect` で `area` 外の描画を切り捨てるため、配置式が
//! はみ出しても安全。

use std::hash::Hash;
use std::time::{Duration, Instant};

use daw_ui_renderer::{Rect, RectCommand};

use crate::id::WidgetId;
use crate::input::PointerFrame;
use crate::ui::Ui;

/// scrollbar の幅 (px)。track と thumb 共通。
///
/// **`scroll_area` の外に置くものが scrollbar と重ならないよう自分の高さ / 幅を
/// 詰めるとき**も、 リテラルを書き写さずこの値を引く (daw_01 の mixer は横
/// scrollbar のぶん strip を短くする — 詰めないとメーターの下端が隠れる)。
pub const SCROLLBAR_W: f32 = 10.0;
/// thumb の最低長さ (px)。content_size が極端に大きいときも掴める大きさを保つ。
const THUMB_MIN_LEN: f32 = 24.0;

/// 溝を押し続けたとき、2 ページ目を送るまでの待ち。
const PAGE_REPEAT_DELAY: Duration = Duration::from_millis(400);
/// 3 ページ目以降の間隔。
const PAGE_REPEAT_INTERVAL: Duration = Duration::from_millis(50);

/// scroll_area の永続状態。
#[derive(Debug, Default)]
pub(crate) struct ScrollState {
    pub offset: (f32, f32),
    /// 掴んでいる scrollbar (どちらの軸か + 掴み方)。
    grab: Option<(Axis, BarGrab)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Axis {
    Vertical,
    Horizontal,
}

/// scrollbar 1 本の掴み方 (press から release まで)。`scroll_area` と popup の縦スクロール
/// ([`crate::ui::Ui::popup_scroll`]) が同じ [`bar_update`] で進める。
///
/// 操作: thumb はドラッグ、溝 (thumb の外) は press でその側へ 1 ページ、
/// 押し続けると thumb がポインタに届くまで送り続ける。Shift+press はその位置へ thumb を運んで
/// そのままドラッグ。
#[derive(Debug, Clone, Copy)]
pub(crate) enum BarGrab {
    /// thumb をドラッグ中: 押下時の pointer 座標 (この軸) と、押下時の offset。
    Thumb { pointer: f32, offset: f32 },
    /// 溝を押してページ送り中: 送る向き (`-1.0` / `1.0`) と、次に送る時刻。
    Page { dir: f32, next: Instant },
}

/// scrollbar 1 本の寸法 (1 軸ぶん)。
#[derive(Debug, Clone, Copy)]
pub(crate) struct BarGeom {
    /// 溝の始点 (この軸の座標)。
    pub track_start: f32,
    /// 溝の長さ。
    pub track_len: f32,
    /// 中身の長さ。
    pub content: f32,
    /// 見えている長さ (thumb の長さを決める)。
    pub viewport: f32,
    /// 溝の press 1 回で送る量 (実際に見えている長さ。もう一方の scrollbar の帯は含めない)。
    pub page: f32,
    /// offset の上限 (`content - viewport`)。
    pub max: f32,
}

/// このフレームの pointer (1 軸ぶん)。
#[derive(Debug, Clone, Copy)]
pub(crate) struct BarPointer {
    /// この軸の座標。window の外なら `None`。
    pub pos: Option<f32>,
    /// pointer が溝の矩形の中にあるか (thumb の上も含む)。
    pub in_track: bool,
    /// ボタンと修飾キー。
    pub frame: PointerFrame,
}

/// scrollbar 1 本を 1 フレーム進め、新しい offset を返す ([`BarGrab`] の操作)。
pub(crate) fn bar_update(grab: &mut Option<BarGrab>, geom: BarGeom, offset: f32, pointer: BarPointer, now: Instant) -> f32 {
    if geom.max <= 0.0 {
        *grab = None;
        return 0.0;
    }
    let thumb = thumb_len(geom.content, geom.viewport, geom.track_len);
    let slack = geom.track_len - thumb;
    let thumb_start = |offset: f32| geom.track_start + slack * (offset / geom.max);
    let page = |offset: f32, dir: f32| (offset + dir * geom.page).clamp(0.0, geom.max);
    let mut offset = offset.clamp(0.0, geom.max);
    let frame = pointer.frame;

    if frame.primary_just_pressed
        && pointer.in_track
        && let Some(p) = pointer.pos
    {
        let start = thumb_start(offset);
        if (start..start + thumb).contains(&p) {
            *grab = Some(BarGrab::Thumb { pointer: p, offset });
        } else if frame.modifiers.shift {
            // thumb の中央をポインタへ運び、そのままドラッグへ。
            offset = ((p - geom.track_start - thumb * 0.5) / slack.max(1.0) * geom.max).clamp(0.0, geom.max);
            *grab = Some(BarGrab::Thumb { pointer: p, offset });
        } else {
            let dir = if p < start { -1.0 } else { 1.0 };
            offset = page(offset, dir);
            *grab = Some(BarGrab::Page { dir, next: now + PAGE_REPEAT_DELAY });
        }
    }
    match grab {
        Some(BarGrab::Thumb { pointer: anchor, offset: anchor_offset }) => {
            if let Some(p) = pointer.pos {
                offset = (*anchor_offset + (p - *anchor) / slack.max(1.0) * geom.max).clamp(0.0, geom.max);
            }
        }
        Some(BarGrab::Page { dir, next }) => {
            // 押したまま溝の上に居て、thumb がまだポインタに届いていない間だけ送る。
            if frame.primary_pressed
                && pointer.in_track
                && now >= *next
                && let Some(p) = pointer.pos
            {
                let start = thumb_start(offset);
                let short_of_pointer = if *dir < 0.0 { p < start } else { p >= start + thumb };
                if short_of_pointer {
                    offset = page(offset, *dir);
                    *next = now + PAGE_REPEAT_INTERVAL;
                }
            }
        }
        None => {}
    }
    // ページ送りはボタンを離したら終わり (release が他の窓に隠れて届かなくても残さない)。
    let page_ended =
        matches!(grab, Some(BarGrab::Page { .. })) && !frame.primary_pressed && !frame.primary_just_pressed;
    if frame.primary_just_released || page_ended {
        *grab = None;
    }
    offset
}

impl<'a, M: ?Sized + 'static> Ui<'a, M> {
    /// `id` で識別される scroll_area の現在の offset を取得。
    /// 同じ `id` で `scroll_area` がまだ呼ばれていなければ `(0.0, 0.0)`。
    pub fn scroll_offset(&mut self, id: impl Hash) -> (f32, f32) {
        let wid = WidgetId::ROOT.child((b"scroll_area", &id));
        let state: &mut ScrollState = self.widget_state(wid);
        state.offset
    }

    /// `id` で識別される scroll_area の offset を外から書き換える。
    /// Ctrl+Wheel zoom などで anchor 維持式に offset を更新するときに使う。
    /// 値は scroll_area 側でフレーム時に `[0, max]` にクランプされる。
    pub fn set_scroll_offset(&mut self, id: impl Hash, offset: (f32, f32)) {
        let wid = WidgetId::ROOT.child((b"scroll_area", &id));
        let state: &mut ScrollState = self.widget_state(wid);
        state.offset = offset;
    }

    /// scroll_area widget。`rect` 内に `content_size` のコンテンツを表示し、
    /// はみ出し部分を scrollbar で操作可能にする。
    ///
    /// `content_size` は (content_w, content_h)。`rect.w / rect.h` より大きい軸に
    /// scrollbar が出る。
    ///
    /// closure には `(ui, offset)` が渡される。`offset = (offset_x, offset_y)` は
    /// 「コンテンツ左上が viewport 左上から何 px 上 / 左にあるか」(= scroll 量)。
    /// 内側の widget は `area.x - offset.0` / `area.y - offset.1` を起点に配置する。
    ///
    /// 戻り値: 現在の `offset`。利用者が外側で別の widget の位置に同期させる用途で使う。
    #[allow(clippy::too_many_lines)]
    pub fn scroll_area<F>(
        &mut self,
        id: impl Hash,
        rect: Rect,
        content_size: (f32, f32),
        f: F,
    ) -> (f32, f32)
    where
        F: FnOnce(&mut Ui<'a, M>, (f32, f32)),
    {
        let wid = WidgetId::ROOT.child((b"scroll_area", &id));
        let pointer = self.pointer;
        let max_x = (content_size.0 - rect.w).max(0.0);
        let max_y = (content_size.1 - rect.h).max(0.0);
        let need_v = max_y > 0.0;
        let need_h = max_x > 0.0;

        // ---- 1. wheel scroll を消費 (rect 内の pointer のみ) ----
        // 縦横どちらもあふれていない (= スクロールしようがない) scroll_area は wheel を
        // **消費しない**。 消費すると、 内側にネストした「今はスクロール不要な」 領域が
        // 親のホイール操作 (例: mixer strip 列の横スクロール) を無言で殺してしまう。
        // 前フレームに子 widget が「このホイールは自分が使う」と claim した矩形の上でも消費しない
        // (EQ カーブの点のホイール = Q。 [`crate::wheel`] の module doc)。
        let scroll = if (need_v || need_h) && !self.wheel_claimed_at_pointer() {
            self.take_scroll_in_rect(rect)
        } else {
            (0.0, 0.0)
        };

        // ---- 2. scrollbar の操作 + offset 更新 ----
        // M9 Phase 45g (daw_01 conversation #010): 当たり判定の thumb は **wheel 適用後の
        // 現在 offset** で計算する。旧実装は `offset = 0.0` で計算していたため、scrolled 状態
        // で thumb の描画位置と hit-test 位置が乖離して drag が始まらない bug があった。
        let v_track_rect = vertical_scrollbar_rect(rect, need_h);
        let h_track_rect = horizontal_scrollbar_rect(rect, need_v);

        let scrolled = scroll.0.abs() > 1e-4 || scroll.1.abs() > 1e-4;
        let now = self.now;
        // 開いている popup (menu / dropdown の一覧) の下に溝が隠れているときは、その press を拾わない
        // (ホイールと同じ基準。溝の上に重なった項目の click で背後がページ送りされる)。
        let covered = self.pointer_blocked_by_modal_popup();
        let button_idle = self.primary_idle();
        let (offset, v_thumb_rect, h_thumb_rect, pressed_bar, paging) = {
            let state: &mut ScrollState = self.widget_state(wid);
            if button_idle {
                state.grab = None;
            }
            // wheel 適用 (winit 慣行: y > 0 = wheel up = view 上方向)。offset.y -= scroll.y
            // で「wheel down → offset 増 → 下のコンテンツが見える」になる。
            // M14 Phase 115 (daw_01 #089): 横だけあふれる領域 (need_h && !need_v、 例: mixer の
            // track strip 列) では plain 縦ホイール (scroll.1) を横 offset に回す (= 横一列レイアウト
            // で縦ホイール横スクロールの DAW / browser 慣習)。横ホイール (scroll.0 = Shift+wheel /
            // トラックパッド水平) は常に横 offset。縦あふれがあれば従来どおり縦ホイール → 縦。
            // 符号は既存の `offset -= scroll` を共有するので wheel down → 右スクロールで一貫する。
            let v_wheel_to_h = need_h && !need_v;
            let h_scroll = scroll.0 + if v_wheel_to_h { scroll.1 } else { 0.0 };
            let v_scroll = if v_wheel_to_h { 0.0 } else { scroll.1 };
            state.offset.0 = (state.offset.0 - h_scroll).clamp(0.0, max_x);
            state.offset.1 = (state.offset.1 - v_scroll).clamp(0.0, max_y);

            // scrollbar の press / ドラッグ / ページ送り ([`BarGrab`])。当たり判定は wheel 適用後の
            // 現在 offset の thumb で取る (`bar_update` の中)。掴めるのは 1 本だけ。
            let on = |track: Rect| !covered && pointer.pos.is_some_and(|(px, py)| track.contains(px, py));
            let in_v = need_v && on(v_track_rect);
            let in_h = need_h && !in_v && on(h_track_rect);
            let inner = inner_viewport_rect(rect, need_h, need_v);
            let mut v_grab = match state.grab {
                Some((Axis::Vertical, grab)) => Some(grab),
                _ => None,
            };
            let mut h_grab = match state.grab {
                Some((Axis::Horizontal, grab)) => Some(grab),
                _ => None,
            };
            let bar_pointer = |pos: Option<f32>, in_track: bool| BarPointer { pos, in_track, frame: pointer };
            let v_geom = BarGeom {
                track_start: v_track_rect.y,
                track_len: v_track_rect.h,
                content: content_size.1,
                viewport: rect.h,
                page: inner.h,
                max: max_y,
            };
            let h_geom = BarGeom {
                track_start: h_track_rect.x,
                track_len: h_track_rect.w,
                content: content_size.0,
                viewport: rect.w,
                page: inner.w,
                max: max_x,
            };
            state.offset.1 =
                bar_update(&mut v_grab, v_geom, state.offset.1, bar_pointer(pointer.pos.map(|p| p.1), in_v), now);
            state.offset.0 =
                bar_update(&mut h_grab, h_geom, state.offset.0, bar_pointer(pointer.pos.map(|p| p.0), in_h), now);
            state.grab = v_grab.map(|g| (Axis::Vertical, g)).or(h_grab.map(|g| (Axis::Horizontal, g)));
            let paging = matches!(state.grab, Some((_, BarGrab::Page { .. }))) && (in_v || in_h);

            // 描画する thumb (このフレームの操作を反映した後の offset)。
            let v_thumb_rect = need_v
                .then(|| thumb_rect_vertical(v_track_rect, content_size.1, rect.h, state.offset.1, max_y));
            let h_thumb_rect = need_h
                .then(|| thumb_rect_horizontal(h_track_rect, content_size.0, rect.w, state.offset.0, max_x));

            (state.offset, v_thumb_rect, h_thumb_rect, in_v || in_h, paging)
        };
        // scrollbar (thumb も溝も) の press の所有者を名乗る (r.md #122 / [`crate::click`])。
        if pointer.primary_just_pressed && pressed_bar {
            self.claim_press(wid);
        }

        // wheel scroll 直後と、溝の上で押し続けてページを送っている間 (次に送る時刻は入力が無くても来る) は
        // 次フレーム再描画を要求する。
        if scrolled || paging {
            self.request_redraw();
        }

        // ---- 3. 内側を with_clip_rect で描画 ----
        // viewport rect は scrollbar 領域を除いた本体エリア (scrollbar との重なり禁止)。
        // 当たり判定も viewport で切る: スクロールで外へ出た widget は見えないので、 その位置の
        // click / hover / ホイールを受けさせない ([`crate::hit_clip`])。
        let viewport = inner_viewport_rect(rect, need_h, need_v);
        self.with_clip_rect(viewport, |ui| {
            ui.with_hit_clip(viewport, |ui| f(ui, offset));
        });

        // ---- 4. scrollbar 描画 (track + thumb)。thumb はこのフレームの操作を反映した後の位置 ----
        // 溝と thumb は専用トークン (grid_line からの alpha 派生ではない): ライトテーマでは
        // 溝を「薄い暗」、thumb を「濃い暗」にする必要があり、alpha だけでは表現できない。
        let p = self.palette();
        if let Some(thumb) = v_thumb_rect {
            self.push_rect(RectCommand::uniform_radius(v_track_rect, p.scrollbar_track, 2.0));
            let hovered = pointer.pos.is_some_and(|(px, py)| thumb.contains(px, py));
            self.push_rect(RectCommand::uniform_radius(
                thumb,
                if hovered { p.scrollbar_thumb_hover } else { p.scrollbar_thumb },
                3.0,
            ));
        }
        if let Some(thumb) = h_thumb_rect {
            self.push_rect(RectCommand::uniform_radius(h_track_rect, p.scrollbar_track, 2.0));
            let hovered = pointer.pos.is_some_and(|(px, py)| thumb.contains(px, py));
            self.push_rect(RectCommand::uniform_radius(
                thumb,
                if hovered { p.scrollbar_thumb_hover } else { p.scrollbar_thumb },
                3.0,
            ));
        }

        offset
    }
}

/// 縦 scrollbar の track 矩形 (rect の右端、横 scrollbar がある場合は下端を空ける)。
pub(crate) fn vertical_scrollbar_rect(rect: Rect, has_horizontal: bool) -> Rect {
    let h_offset = if has_horizontal { SCROLLBAR_W } else { 0.0 };
    Rect {
        x: rect.x + rect.w - SCROLLBAR_W,
        y: rect.y,
        w: SCROLLBAR_W,
        h: (rect.h - h_offset).max(0.0),
    }
}

/// 横 scrollbar の track 矩形 (rect の下端、縦 scrollbar がある場合は右端を空ける)。
fn horizontal_scrollbar_rect(rect: Rect, has_vertical: bool) -> Rect {
    let v_offset = if has_vertical { SCROLLBAR_W } else { 0.0 };
    Rect {
        x: rect.x,
        y: rect.y + rect.h - SCROLLBAR_W,
        w: (rect.w - v_offset).max(0.0),
        h: SCROLLBAR_W,
    }
}

/// scrollbar を除いた viewport (内側描画領域)。
fn inner_viewport_rect(rect: Rect, has_horizontal: bool, has_vertical: bool) -> Rect {
    let v_offset = if has_vertical { SCROLLBAR_W } else { 0.0 };
    let h_offset = if has_horizontal { SCROLLBAR_W } else { 0.0 };
    Rect {
        x: rect.x,
        y: rect.y,
        w: (rect.w - v_offset).max(0.0),
        h: (rect.h - h_offset).max(0.0),
    }
}

fn thumb_len(content: f32, viewport: f32, track: f32) -> f32 {
    if content <= 0.0 {
        return track;
    }
    ((viewport / content) * track).max(THUMB_MIN_LEN).min(track)
}

/// 縦 thumb の矩形 (track 内の現在位置)。popup の縦スクロール
/// ([`crate::ui::Ui::popup_scroll`]) も同じ寸法規則を共有する。
pub(crate) fn thumb_rect_vertical(
    track: Rect,
    content_h: f32,
    viewport_h: f32,
    offset_y: f32,
    max_y: f32,
) -> Rect {
    let thumb_h = thumb_len(content_h, viewport_h, track.h);
    let frac = if max_y > 0.0 { offset_y / max_y } else { 0.0 };
    let thumb_y = track.y + (track.h - thumb_h) * frac;
    Rect { x: track.x, y: thumb_y, w: track.w, h: thumb_h }
}

fn thumb_rect_horizontal(track: Rect, content_w: f32, viewport_w: f32, offset_x: f32, max_x: f32) -> Rect {
    let thumb_w = thumb_len(content_w, viewport_w, track.w);
    let frac = if max_x > 0.0 { offset_x / max_x } else { 0.0 };
    let thumb_x = track.x + (track.w - thumb_w) * frac;
    Rect { x: thumb_x, y: track.y, w: thumb_w, h: track.h }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn thumb_len_full_visible_returns_track() {
        // content 100 viewport 100 → thumb = track 全体
        assert_eq!(thumb_len(100.0, 100.0, 200.0), 200.0);
    }

    #[test]
    fn thumb_len_half_visible_returns_half() {
        // content 200 viewport 100 → thumb = track / 2
        assert_eq!(thumb_len(200.0, 100.0, 200.0), 100.0);
    }

    #[test]
    fn thumb_len_min_clamped() {
        // content 10000 viewport 100 → thumb = 200 * 0.01 = 2px、min 24 にクランプ
        assert_eq!(thumb_len(10000.0, 100.0, 200.0), THUMB_MIN_LEN);
    }

    #[test]
    fn thumb_position_at_top() {
        let track = Rect { x: 0.0, y: 0.0, w: 10.0, h: 200.0 };
        let r = thumb_rect_vertical(track, 400.0, 200.0, 0.0, 200.0);
        assert_eq!(r.y, 0.0);
    }

    #[test]
    fn thumb_position_at_bottom() {
        let track = Rect { x: 0.0, y: 0.0, w: 10.0, h: 200.0 };
        // content 400, viewport 200, max_y 200, offset 200 = 一番下
        let r = thumb_rect_vertical(track, 400.0, 200.0, 200.0, 200.0);
        // thumb_h = 100 (track 200 * 200/400)、frac = 1.0、thumb_y = 0 + (200 - 100) * 1 = 100
        assert_eq!(r.y, 100.0);
    }

    /// M9 Phase 45g (daw_01 conversation #010): scrolled 状態で thumb 位置を click → drag 開始
    /// regression。旧実装は drag 判定用 thumb_rect が `offset = 0.0` で計算されたため、scrolled
    /// 状態 (thumb が track 上端から離れた位置) を click しても hit-test が空振りして drag が始まら
    /// なかった。修正後は **wheel 適用後の現在 `state.offset`** で thumb_rect を計算するので、
    /// scrolled thumb 位置で click → drag が始まり、その後 pointer move で offset が動く。
    #[test]
    fn drag_starts_at_scrolled_thumb_position() {
        use daw_ui_platform::PhysicalSize;
        use daw_ui_renderer::Scene;

        use crate::input::{FrameInput, PointerFrame};
        use crate::ui::UiHost;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 400, height: 400 };

        // viewport 200、content 600 → max_y = 400、thumb_len = 200*200/600 ≈ 66.7 (THUMB_MIN_LEN
        // 24 を超えるので clamp なし)。
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 200.0 };
        let content = (100.0_f32, 600.0_f32);
        let max_y = (content.1 - area.h).max(0.0); // = 400

        // 1) wheel で 200 px 下へスクロール (offset_y = 200)。
        let input = FrameInput {
            pointer: PointerFrame {
                pos: Some((50.0, 50.0)),
                scroll_delta: (0.0, -200.0),
                ..PointerFrame::default()
            },
            ..FrameInput::default()
        };
        let _ = host.frame_to_edits(&(), &mut scene, screen, input, |(), ui| {
            ui.scroll_area("test", area, content, |_, _| {});
        });

        // 2) 次フレーム: thumb 描画位置 (現在 offset 反映) を計算。frac = 0.5 で thumb は track の
        // 中央付近 (y > 1.0) に来る。
        let track = vertical_scrollbar_rect(area, false);
        let thumb_at_scrolled =
            thumb_rect_vertical(track, content.1, area.h, 200.0, max_y);
        assert!(
            thumb_at_scrolled.y > 1.0,
            "scrolled thumb は track 上端から離れる (旧 bug の root cause): y={}",
            thumb_at_scrolled.y
        );

        // 3) scrolled thumb 位置を press。
        let press_x = thumb_at_scrolled.x + 1.0;
        let press_y = thumb_at_scrolled.y + 5.0;
        let input = FrameInput {
            pointer: PointerFrame {
                pos: Some((press_x, press_y)),
                primary_just_pressed: true,
                primary_pressed: true,
                ..PointerFrame::default()
            },
            ..FrameInput::default()
        };
        let _ = host.frame_to_edits(&(), &mut scene, screen, input, |(), ui| {
            ui.scroll_area("test", area, content, |_, _| {});
        });

        // 4) 30px 下に move + release。drag が成立していれば offset.1 が 200 から増える。
        let observed = std::cell::Cell::new((0.0_f32, 0.0_f32));
        let input = FrameInput {
            pointer: PointerFrame {
                pos: Some((press_x, press_y + 30.0)),
                primary_just_released: true,
                ..PointerFrame::default()
            },
            ..FrameInput::default()
        };
        let _ = host.frame_to_edits(&(), &mut scene, screen, input, |(), ui| {
            let off = ui.scroll_area("test", area, content, |_, _| {});
            observed.set(off);
        });
        let off = observed.get();
        // drag 成立 → offset.1 > 200 (下方向 drag で増)。旧 bug なら offset.1 == 200 のまま。
        assert!(
            off.1 > 200.0,
            "scrolled thumb 位置からの下方向 drag で offset.1 が 200 から進む (got {})",
            off.1
        );
    }

    /// 溝 (thumb の外) の press はその側へ 1 ページ送る。押したままでも待ち時間の前は送り直さず、
    /// 待ち時間を過ぎると thumb がポインタに届くまで送り、届いたら止まる。Shift+press はその位置へ運ぶ。
    #[test]
    fn track_press_pages_then_repeats_until_thumb_reaches_pointer() {
        // 溝 200、中身 1000、見えている 200 → thumb 40、max 800、1 ページ = 200。
        let geom =
            BarGeom { track_start: 0.0, track_len: 200.0, content: 1000.0, viewport: 200.0, page: 200.0, max: 800.0 };
        let pointer = |pos: f32, just_pressed: bool, shift: bool| BarPointer {
            pos: Some(pos),
            in_track: true,
            frame: PointerFrame {
                primary_just_pressed: just_pressed,
                primary_pressed: true,
                modifiers: daw_ui_platform::Modifiers { shift, ..Default::default() },
                ..PointerFrame::default()
            },
        };
        let t0 = Instant::now();
        let mut grab = None;

        // thumb は 0..40。溝の y=130 を press → 下へ 1 ページ。
        let off = bar_update(&mut grab, geom, 0.0, pointer(130.0, true, false), t0);
        assert_eq!(off, 200.0);
        // 押したまま、待ち時間の前は動かない。
        let off = bar_update(&mut grab, geom, off, pointer(130.0, false, false), t0 + Duration::from_millis(100));
        assert_eq!(off, 200.0);
        // 待ち時間を過ぎると次のページ (thumb = 80..120。まだポインタに届かない)。
        let t1 = t0 + PAGE_REPEAT_DELAY;
        let off = bar_update(&mut grab, geom, off, pointer(130.0, false, false), t1);
        assert_eq!(off, 400.0);
        // 間隔ごとにもう 1 ページ (thumb = 120..160 でポインタに届く)。
        let t2 = t1 + PAGE_REPEAT_INTERVAL;
        let off = bar_update(&mut grab, geom, off, pointer(130.0, false, false), t2);
        assert_eq!(off, 600.0);
        // 届いた後は押し続けても送らない。
        let off = bar_update(&mut grab, geom, off, pointer(130.0, false, false), t2 + Duration::from_secs(1));
        assert_eq!(off, 600.0);

        // Shift+press: thumb の中央が y=180 に来る位置へ (上限で止まる)。
        let mut grab = None;
        let off = bar_update(&mut grab, geom, 0.0, pointer(180.0, true, true), t0);
        assert_eq!(off, 800.0);
        assert!(matches!(grab, Some(BarGrab::Thumb { .. })), "そのままドラッグへ移る");
    }

    /// 1 フレーム分の wheel を scroll_area に与えて返り値 offset を観測するヘルパ。
    /// `scroll_delta` も返り値 `offset` も単位は **px** (入力層が LINE_HEIGHT_PX で px 化済の前提)。
    fn wheel_once(area: Rect, content: (f32, f32), scroll_delta: (f32, f32)) -> (f32, f32) {
        use daw_ui_platform::PhysicalSize;
        use daw_ui_renderer::Scene;

        use crate::input::{FrameInput, PointerFrame};
        use crate::ui::UiHost;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 400, height: 400 };
        let observed = std::cell::Cell::new((0.0_f32, 0.0_f32));
        let input = FrameInput {
            pointer: PointerFrame {
                pos: Some((area.x + area.w * 0.5, area.y + area.h * 0.5)),
                scroll_delta,
                ..PointerFrame::default()
            },
            ..FrameInput::default()
        };
        let _ = host.frame_to_edits(&(), &mut scene, screen, input, |(), ui| {
            let off = ui.scroll_area("test", area, content, |_, _| {});
            observed.set(off);
        });
        observed.get()
    }

    /// M14 Phase 115 (daw_01 #089): 横だけあふれる領域 (need_h && !need_v) では plain 縦ホイール
    /// (scroll.1) が横 offset を動かす。wheel down (scroll.1 < 0) → 右スクロール (offset.0 増)。
    #[test]
    fn vertical_wheel_scrolls_horizontally_when_only_horizontal_overflow() {
        // area 100x200、content (600, 200) → max_x=500 (need_h)、max_y=0 (!need_v)。
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 200.0 };
        let content = (600.0_f32, 200.0_f32);
        // wheel down: scroll_delta.1 = -200 → offset.0 = 0 - (-200) = 200。offset.1 は max_y=0 で 0 のまま。
        let off = wheel_once(area, content, (0.0, -200.0));
        assert!(
            (off.0 - 200.0).abs() < 1e-3,
            "縦ホイール (wheel down) が横 offset を 200 まで動かす (got {})",
            off.0
        );
        assert!(off.1.abs() < 1e-3, "縦あふれ無しなので offset.1 は 0 のまま (got {})", off.1);
    }

    /// M14 Phase 115: 縦あふれがある領域では plain 縦ホイールは従来どおり縦 offset を動かす
    /// (横 offset には回さない = 回帰防止)。
    #[test]
    fn vertical_wheel_stays_vertical_when_vertical_overflow_present() {
        // area 100x200、content (600, 600) → max_x=500 (need_h) かつ max_y=400 (need_v)。
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 200.0 };
        let content = (600.0_f32, 600.0_f32);
        let off = wheel_once(area, content, (0.0, -200.0));
        assert!(
            (off.1 - 200.0).abs() < 1e-3,
            "縦あふれありなので縦ホイールは縦 offset を動かす (got {})",
            off.1
        );
        assert!(off.0.abs() < 1e-3, "横 offset には回さない (got {})", off.0);
    }

    /// M14 Phase 115: 横ホイール (scroll.0 = Shift+wheel / トラックパッド水平) は overflow 構成に
    /// 関係なく常に横 offset を動かす (#089 の規則 2、従来挙動の維持)。
    #[test]
    fn horizontal_wheel_always_scrolls_horizontally() {
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 200.0 };
        let content = (600.0_f32, 200.0_f32);
        let off = wheel_once(area, content, (-200.0, 0.0));
        assert!(
            (off.0 - 200.0).abs() < 1e-3,
            "横ホイールが横 offset を 200 まで動かす (got {})",
            off.0
        );
    }
}
