//! primary click の判定 — 「press も release も同じ widget の上」 を 1 箇所で決める
//! (daw_01 r.md #122)。
//!
//! immediate-mode では release フレームの pointer 位置しか見えないので、 素朴に
//! 「rect 内で `primary_just_released`」 を click とみなすと **別の widget で始めた
//! ドラッグの終わり** まで click に化ける (数値欄を縦にドラッグして、 たまたま dropdown の
//! 上で離すと dropdown が開く)。 widget ごとに `press_started_inside` を持つと、 press を
//! 受けた widget が release 側より後に描かれる配置で釣り合わず、 同じバグが widget の数だけ
//! 再発する。
//!
//! そこで press の **所有者** を `UiHost` がフレームを跨いで 1 つだけ持つ:
//! - press フレームに、 pointer が自分の rect 内だった widget が [`Ui::primary_click`] で
//!   所有者になる (同じフレームで複数が名乗れば後勝ち = 後に描かれる方が手前)。
//! - ドラッグ系の widget (数値欄 / knob / fader / scrollbar …) は click を返さないが、
//!   press を掴んだことを [`Ui::claim_press`] で宣言する。 これで「行の中の fader を
//!   ドラッグして行の上で離す」 が行の click にならない。
//! - release フレームに `clicked` が立つのは **所有者だけ**。 所有者不在 (背景 / ドラッグ
//!   widget で始まった press) の release は誰の click にもならない。
//! - release フレームの末尾で所有者は消える。 次の press で必ず取り直す。
//!
//! 「rect 内で `primary_just_released`」 を click として直接読む widget を新しく書かないこと。
//! release だけ見る判定は全部この口を通す。
//!
//! ## 当たり判定が重なる点は近さで取り合う (daw_01 r.md #129)
//!
//! 矩形の中をドラッグする点 (EQ カーブの点) は当たり円が見た目より大きく、隣の点と重なる。
//! 「後勝ち」 だけだと重なりを押したとき先に名乗った点も session を始めてしまい、1 回の press で
//! 複数の点が動く。そこで点は [`Ui::claim_press_at`] で **近さを添えて** 名乗り、今の所有者より
//! 近いときだけ所有者になる (同じ距離なら後に描いた = 手前)。先に名乗って奪われた点は
//! continuation フレームに [`Ui::press_taken_from`] を見て session を捨てる。
//!
//! 押す前の hover の強調とホイールも同じ点へ向けるため、当たり判定の中にいる点は毎フレーム
//! [`Ui::nearest_under_pointer`] で近さを申告し、**前フレームに最も近かった点** だけが勝者になる
//! (描画順の後ろにいる点の近さは同じフレームでは分からないので 1 フレーム遅れ、
//! [`Ui::claim_wheel_in_rect`] と同じ)。
//!
//! 1 つの widget が自分の中に当たり判定の重なりうる点を複数持つとき (オートメーションの点 / MSEG のノードと
//! 曲げの手がかり / 映像のハンドル) も規則は同じ。[`NearestHit`] で widget の中の近い 1 つを選び、その距離で
//! 上の 2 本を呼んで widget をまたいで取り合う。

use daw_ui_renderer::Rect;

use crate::id::WidgetId;
use crate::ui::Ui;

/// 当たり判定が重なりうる候補から **近い 1 つ** を選ぶ規則 (module doc) の唯一の実装。
///
/// 当たり判定の中にいる候補を **描画順** (後ろほど手前) に [`Self::offer`] で申告し、[`Self::best`] で勝者を取る。
/// 最も近い候補が勝ち、同じ距離なら後に申告した方 (手前)。当たり判定の外の候補は申告しない。
/// widget をまたぐ取り合い ([`Ui::claim_press_at`] / [`Ui::nearest_under_pointer`]) も同じ規則で比べる。
#[derive(Debug, Clone, Copy)]
pub struct NearestHit<T> {
    best: Option<(T, f32)>,
}

impl<T> Default for NearestHit<T> {
    fn default() -> Self {
        Self { best: None }
    }
}

impl<T> NearestHit<T> {
    /// `candidate` を判定の中心からの距離 `distance` (px) と一緒に申告する。
    pub fn offer(&mut self, candidate: T, distance: f32) {
        if self.best.as_ref().is_none_or(|&(_, best)| wins(distance, best)) {
            self.best = Some((candidate, distance));
        }
    }

    /// 勝者とその距離 (申告が無ければ `None`)。
    pub fn best(self) -> Option<(T, f32)> {
        self.best
    }
}

impl<T> FromIterator<(T, f32)> for NearestHit<T> {
    /// 描画順に並んだ `(候補, 距離)` を順に申告する。
    fn from_iter<I: IntoIterator<Item = (T, f32)>>(iter: I) -> Self {
        let mut hit = Self::default();
        for (candidate, distance) in iter {
            hit.offer(candidate, distance);
        }
        hit
    }
}

/// 後から申告した距離 `distance` が今の勝者 `best` に勝つか (近い、または同じ距離 = 後に描いた方)。
fn wins(distance: f32, best: f32) -> bool {
    distance <= best
}

/// press の所有者と、近さで取り合う当たり判定の勝者。`UiHost` がフレームを跨いで 1 つだけ持つ。
#[derive(Debug, Default)]
pub(crate) struct PointerClaims {
    /// 直近の primary press の所有者 (press〜release の間だけ `Some`)。
    press: Option<PressClaim>,
    /// [`Ui::nearest_under_pointer`] の `[前フレームの勝者, 今フレームの暫定勝者]`。
    nearest: [NearestHit<WidgetId>; 2],
}

#[derive(Debug, Clone, Copy)]
struct PressClaim {
    wid: WidgetId,
    /// [`Ui::claim_press_at`] で名乗ったときの近さ (px)。`None` = 近さを持たない名乗り。
    distance: Option<f32>,
}

impl PointerClaims {
    /// フレームの頭。新しい press は所有者を取り直し (前の gesture の所有者が release を取りこぼして
    /// 残っていても引き継がない)、近さの勝者は今フレームの分を空で始める。
    pub(crate) fn begin_frame(&mut self, primary_just_pressed: bool) {
        if primary_just_pressed {
            self.press = None;
        }
        self.nearest = [self.nearest[1], NearestHit::default()];
    }

    /// release フレームの末尾 (press の所有者は release で終わる) と、[`Ui::drop_ongoing_input`]。
    pub(crate) fn end_press(&mut self) {
        self.press = None;
    }

    /// どこかの widget が press を掴んでいるか。
    pub(crate) fn press_held(&self) -> bool {
        self.press.is_some()
    }
}

/// [`Ui::primary_click`] の結果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClickState {
    /// このフレームで click が成立した (press と release の両方がこの widget の上)。
    pub clicked: bool,
    /// この widget で始まった press を、 いま widget の上で保持している (pressed 表示用)。
    pub held: bool,
}

impl<'a, M: ?Sized + 'static> Ui<'a, M> {
    /// primary click 判定の唯一の口。 `inside` は「pointer がこの widget の当たり判定の
    /// 中に居る」 (modal 遮蔽 / popup 開放中の除外は呼び出し側の `inside` に畳む)。
    ///
    /// press フレームに `inside` なら所有者になり、 release フレームに `inside` かつ所有者
    /// なら `clicked`。 所有者は release フレームの末尾に `UiHost` が消す。
    pub fn primary_click(&mut self, wid: WidgetId, inside: bool) -> ClickState {
        let pointer = self.pointer;
        if pointer.primary_just_pressed && inside {
            self.claim_press(wid);
        }
        let owned = self.press_owner() == Some(wid);
        ClickState {
            clicked: pointer.primary_just_released && inside && owned,
            held: owned && inside && pointer.primary_pressed,
        }
    }

    /// press を掴んだドラッグ系 widget が所有者を名乗る。 click は返さないが、 これを
    /// 呼ばないと同じ場所に重なる click widget (行の背景など) が release で click になる。
    /// press フレームで、 掴んだと決めた直後に呼ぶ。
    pub fn claim_press(&mut self, wid: WidgetId) {
        self.pointer_claims.press = Some(PressClaim { wid, distance: None });
    }

    /// 当たり判定が重なりうる widget (ドラッグする点 / ハンドル) が、press を **近さで** 取り合って名乗る
    /// (module doc)。press フレームに当たり判定の中にいる widget がそれぞれ `distance` (判定の中心からの
    /// px) を添えて呼び、今の所有者より近い (同じ距離なら後に描いた = 手前) ときだけ所有者になって
    /// `true` を返す。`false` の widget は session を始めない。近さを持たない所有者 ([`Self::claim_press`] /
    /// [`Self::primary_click`] = 行の背景など) からは従来どおり後勝ちで奪う。
    pub fn claim_press_at(&mut self, wid: WidgetId, distance: f32) -> bool {
        let beaten = self.pointer_claims.press.is_some_and(|c| c.distance.is_some_and(|d| !wins(distance, d)));
        if !beaten {
            self.pointer_claims.press = Some(PressClaim { wid, distance: Some(distance) });
        }
        !beaten
    }

    /// 当たり判定が重なりうる widget の hover / ホイールの勝者か (module doc)。pointer が当たり判定の
    /// 中にある間 **毎フレーム** `distance` を添えて呼ぶ。勝者は **前フレームに最も近かった** widget
    /// (同じ距離なら後に描いた方)。前フレームに誰も申告していなければ、申告した全員を勝者とする。
    pub fn nearest_under_pointer(&mut self, wid: WidgetId, distance: f32) -> bool {
        let claims = &mut *self.pointer_claims;
        claims.nearest[1].offer(wid, distance);
        claims.nearest[0].best().is_none_or(|(w, _)| w == wid)
    }

    /// 現在の press 所有者 (press〜release の間だけ `Some`)。
    pub fn press_owner(&self) -> Option<WidgetId> {
        self.pointer_claims.press.map(|c| c.wid)
    }

    /// `wid` が掴んでいた press が、 もう `wid` のものでない: **同じ press を後から別の widget が
    /// 名乗った** (= 自分の中に描かれる子 widget がドラッグを始めた) か、 離したのを見ないまま
    /// ボタンが上がった ([`Self::primary_idle`])。 ドラッグ (行の並べ替え等) は continuation フレームで
    /// これを見て自分の session を捨てる — でないと「行の中の数値欄をドラッグしたら行まで動く」
    /// (daw_01 r.md #124)。 所有者不在 (背景で始まった press) は「奪われた」 とはみなさない。
    pub fn press_taken_from(&self, wid: WidgetId) -> bool {
        self.primary_idle() || self.press_owner().is_some_and(|o| o != wid)
    }

    /// 前のフレームから続く、 左ボタンのドラッグは無い: ボタンは上がったままで、 このフレームに離したのでもない
    /// (か、 [`Self::drop_ongoing_input`] が断った)。
    ///
    /// ドラッグの session を自分の state に持つ widget は、 これが立ったら捨てる。 描かれていない間 (窓を閉じた /
    /// 別のタブへ移った) や浮かぶ窓の上で離されると release が届かず、 残した session は、 押していないのに
    /// ポインタへ付いて動き、 次の click で確定する。 [`Self::pointer`] は窓や modal の下で隠れるので、 生の
    /// pointer で見る。
    pub fn primary_idle(&self) -> bool {
        let raw = self.pointer_raw;
        self.ongoing_input_dropped || !(raw.primary_pressed || raw.primary_just_pressed || raw.primary_just_released)
    }

    /// [`Self::primary_idle`] の右ボタン版。
    pub(crate) fn secondary_idle(&self) -> bool {
        let raw = self.pointer_raw;
        self.ongoing_input_dropped || !(raw.secondary_pressed || raw.secondary_just_pressed || raw.secondary_just_released)
    }

    /// [`Self::primary_idle`] の中ボタン版。
    pub(crate) fn middle_idle(&self) -> bool {
        let raw = self.pointer_raw;
        self.ongoing_input_dropped || !(raw.middle_pressed || raw.middle_just_pressed || raw.middle_just_released)
    }

    /// daw_01 r.md #127: このフレームに「ボタン (左 / 右 / 中) を押したまま Esc」 が来た。 drag session を
    /// 持つ widget は session を捨てる (値を per-frame で流していた widget は press 時の値へ
    /// 戻す)。 Esc 自体は `UiHost` が shortcut 層の手前で抜くので、 選択解除や窓の close
    /// には化けない。
    pub fn drag_cancel_requested(&self) -> bool {
        self.drag_cancel
    }

    /// **hover 用**のポインタ位置。 別の widget が press を掴んだままドラッグしている間は
    /// `None` (daw_01 r.md #124: ドラッグの通り道の部品が光らない)。 当たり判定 (press /
    /// release / drop 先) には使わない — それらは `pointer().pos` のまま。
    pub fn hover_pos(&self) -> Option<(f32, f32)> {
        if self.hover_blocked { None } else { self.pointer.pos }
    }

    /// `rect` に hover しているか ([`Self::hover_pos`] 基準)。
    pub fn hovers(&self, rect: Rect) -> bool {
        self.hover_pos().is_some_and(|(px, py)| rect.contains(px, py))
    }
}

#[cfg(test)]
mod tests {
    use daw_ui_platform::PhysicalSize;
    use daw_ui_renderer::{Rect, Scene};

    use super::*;
    use crate::edit::Edit;
    use crate::input::{FrameInput, PointerFrame};
    use crate::theme::Palette;
    use crate::ui::UiHost;
    use crate::widgets::knob::KnobStyle;
    use crate::widgets::scrubable_number::{ScrubableNumberFormat, ScrubableNumberStyle};
    use crate::widgets::split_view::Orientation;
    use crate::widgets::xy_point::{XyAxes, XyPointStyle};

    const SCREEN: PhysicalSize = PhysicalSize { width: 400, height: 300 };
    const A: Rect = Rect { x: 0.0, y: 0.0, w: 100.0, h: 50.0 };
    const B: Rect = Rect { x: 0.0, y: 100.0, w: 100.0, h: 50.0 };

    fn frame(pos: (f32, f32), pressed: bool, just_pressed: bool, just_released: bool) -> FrameInput {
        FrameInput {
            pointer: PointerFrame {
                pos: Some(pos),
                primary_pressed: pressed,
                primary_just_pressed: just_pressed,
                primary_just_released: just_released,
                ..PointerFrame::default()
            },
            ..FrameInput::default()
        }
    }

    /// 2 つの widget (A の後に B を描く) を 1 frame 回し、 (A, B) の ClickState を返す。
    fn run(host: &mut UiHost<()>, input: FrameInput) -> (ClickState, ClickState) {
        let mut scene = Scene::new();
        let out = std::cell::Cell::new((ClickState::default(), ClickState::default()));
        host.frame_to_edits(&(), &mut scene, SCREEN, input, |(), ui| {
            let wa = WidgetId::ROOT.child(b"a");
            let wb = WidgetId::ROOT.child(b"b");
            let pa = ui.pointer().pos;
            let a = ui.primary_click(wa, pa.is_some_and(|(x, y)| A.contains(x, y)));
            let b = ui.primary_click(wb, pa.is_some_and(|(x, y)| B.contains(x, y)));
            out.set((a, b));
        });
        out.get()
    }

    #[test]
    fn release_over_another_widget_is_not_its_click() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        // A で press → A の上で保持 (held)。
        let (a, b) = run(&mut host, frame((10.0, 10.0), true, true, false));
        assert!(a.held && !a.clicked && !b.held && !b.clicked);
        // B の上まで動かして離す → どちらの click でもない。
        let (a, b) = run(&mut host, frame((10.0, 110.0), true, false, false));
        assert!(!a.held && !b.held, "A の press は B の上では held にならない");
        let (a, b) = run(&mut host, frame((10.0, 110.0), false, false, true));
        assert!(!a.clicked && !b.clicked, "別 widget で始めた press の release は click でない");
        // release で所有者が消えているので、 次の press が無い release も誰の click でもない。
        let (a, b) = run(&mut host, frame((10.0, 110.0), false, false, true));
        assert!(!a.clicked && !b.clicked);
    }

    #[test]
    fn press_and_release_on_the_same_widget_is_a_click() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        run(&mut host, frame((10.0, 110.0), true, true, false));
        let (a, b) = run(&mut host, frame((20.0, 120.0), false, false, true));
        assert!(b.clicked && !a.clicked);
    }

    /// 押したまま [`Ui::drop_ongoing_input`] を挟んだら、離しても、同じ所にある同じ id の部品の click にならない。
    #[test]
    fn a_press_does_not_click_after_the_input_was_dropped() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        run(&mut host, frame((10.0, 10.0), true, true, false));
        host.frame_to_edits(&(), &mut Scene::new(), SCREEN, frame((10.0, 10.0), true, false, false), |(), ui| ui.drop_ongoing_input());
        let (a, _) = run(&mut host, frame((10.0, 10.0), false, false, true));
        assert!(!a.clicked);
    }

    #[test]
    fn a_drag_widget_that_claims_the_press_takes_it_from_the_row_underneath() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let clicked = std::cell::Cell::new(false);
        let row = WidgetId::ROOT.child(b"row");
        let fader = WidgetId::ROOT.child(b"fader");
        // 行 (A 全体) の中に fader (A の右半分) が後から描かれる。 fader の上で press。
        for input in [
            frame((80.0, 10.0), true, true, false),
            frame((20.0, 10.0), false, false, true),
        ] {
            host.frame_to_edits(&(), &mut scene, SCREEN, input, |(), ui| {
                let pos = ui.pointer().pos;
                let in_row = pos.is_some_and(|(x, y)| A.contains(x, y));
                let c = ui.primary_click(row, in_row);
                if ui.pointer().primary_just_pressed && pos.is_some_and(|(x, _)| x >= 50.0) {
                    ui.claim_press(fader);
                }
                clicked.set(c.clicked);
            });
        }
        assert!(!clicked.get(), "fader のドラッグを行の上で離しても行の click にならない");
    }

    /// 掴んだまま描かれなくなり、その間に離されたドラッグは、また描かれてもポインタに付いて動かない。掴んだままでも、
    /// [`Ui::drop_ongoing_input`] の後の同じ id の部品は続けない。
    #[test]
    fn a_drag_that_cannot_go_on_does_not_follow_the_pointer() {
        fn set(v: f32) -> Edit<f32> {
            Edit::mutate(move |m: &mut f32| *m = v)
        }
        /// 掴む所と、掴んで動かすと model に値を書く widget。
        type Case = (&'static str, (f32, f32), fn(&mut Ui<'_, f32>));
        let cases: [Case; 6] = [
            ("xy_point", (50.0, 25.0), |ui| {
                ui.xy_point_at("w", A, (50.0, 25.0), XyAxes::BOTH, false, &XyPointStyle::from_palette(&Palette::dark()), |p| set(p.0));
            }),
            ("knob", (50.0, 25.0), |ui| {
                ui.knob_at("w", A, 0.5, 0.5, &KnobStyle::default(), set, None);
            }),
            ("number", (50.0, 25.0), |ui| {
                let style = ScrubableNumberStyle::from_palette(&Palette::dark());
                ui.scrubable_number_at("w", A, 0.5, 0.5, ScrubableNumberFormat::Decimal(2), &style, |v| set(v as f32), None, None);
            }),
            ("split_view", (50.0, 25.0), |ui| ui.split_view("w", A, Orientation::Horizontal, 0.5, set, |_, _, _| {})),
            ("scroll_area", (97.0, 3.0), |ui| {
                let offset = ui.scroll_area("w", A, (100.0, 200.0), |_, _| {});
                ui.push_edit(set(offset.1));
            }),
            ("drag_rect", (50.0, 25.0), |ui| {
                if let Some(drag) = ui.take_drag_rect_in_rect(WidgetId::ROOT.child(b"w"), A) {
                    ui.push_edit(set(drag.end.0));
                }
            }),
        ];
        for (name, (x, y), draw) in cases {
            // 数値欄は右と上を足すので、縦横を同じだけ動かすと打ち消し合う。
            let at = |d: f32, pressed, just_pressed, just_released| frame((x + d, y + d * 0.5), pressed, just_pressed, just_released);
            for hidden in [true, false] {
                let mut host: UiHost<f32> = UiHost::no_redraw();
                let mut value = f32::NAN;
                let mut run = |input, draw: &dyn Fn(&mut Ui<'_, f32>)| {
                    host.frame(&mut value, &mut Scene::new(), SCREEN, input, |_, ui| draw(ui));
                    value
                };
                let pressed = run(at(0.0, true, true, false), &draw);
                let moved = run(at(5.0, true, false, false), &draw);
                assert!(moved.is_finite() && moved.to_bits() != pressed.to_bits(), "{name}: 掴めている ({pressed} -> {moved})");
                if hidden {
                    run(at(5.0, false, false, true), &|_| {});
                } else {
                    run(at(10.0, true, false, false), &|ui| {
                        ui.drop_ongoing_input();
                        draw(ui);
                    });
                }
                assert_eq!(run(at(20.0, !hidden, false, false), &draw), moved, "{name} (hidden = {hidden})");
            }
        }
    }
}
