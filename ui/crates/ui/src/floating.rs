//! floating window (開いたまま背後を操作できる常駐の窓) への pointer の配り方。
//!
//! 窓は 2 段で使う: build の **背景 widget より前** に [`Ui::reserve_floating_region`] で自分の矩形を
//! 予約し、**背景の後** に [`Ui::with_floating_region`] の中で自分を描く。予約は背景に対して効く
//! (pointer が矩形の上にある間、背景 widget は pointer を受けない)。
//!
//! 窓どうしの重なりは **予約した順 = 下から上** で決める (描く順と同じ順で予約すること)。
//! pointer の下にある窓のうち一番上の 1 つだけが pointer を受け、その下に隠れた窓は受けない。
//! 押したボタンは、押し始めた窓が離すまで持ち続ける (タイトルバーを掴んで別の窓の上を通っても、
//! ドラッグが止まったり、通り道の窓が反応したりしない)。
//!
//! 背景の widget が開いた popup (メニュー / dropdown) は、どの窓よりも手前に描かれる。pointer がその上にある間は
//! 窓でなく popup が受ける。窓の上 (popup の外) を押したら、popup は閉じる。
//!
//! キーを受け続ける窓は、予約に加えて [`Ui::floating_region_takes_focus`] を呼ぶ (focus の規則は `ui/focus.rs`)。

use std::hash::Hash;

use daw_ui_renderer::Rect;

use crate::id::WidgetId;
use crate::input::PointerFrame;
use crate::ui::{Ui, masked_pointer};

/// このフレームに予約された floating window 1 つ。
#[derive(Debug, Clone, Copy)]
pub(crate) struct FloatingRegion {
    id: WidgetId,
    rect: Rect,
    /// 予約の順に関係なく、他のどの floating window よりも上として扱う。
    exclusive: bool,
    /// focus を持つ窓の一部なら、その窓 ([`Ui::floating_region_takes_focus`])。
    focus_window: Option<WidgetId>,
}

/// このフレームの floating window の状態 ([`Ui`] がフレームごとに作る)。
#[derive(Debug, Default)]
pub(crate) struct FloatingFrame {
    /// 予約された窓 (予約順 = 下から上)。
    regions: Vec<FloatingRegion>,
    /// pointer の配り先。最初の [`Ui::with_floating_region`] で 1 回だけ決める
    /// (それまでに全部の窓の予約が済んでいること)。
    routing: Option<Routing>,
    /// 予約で背景の pointer を隠した。
    masked: bool,
    /// いま中身を描いている窓 ([`Ui::with_floating_region`] の中)。
    drawing: Option<WidgetId>,
    /// 背景から隠したダブルクリック (release で成立 / press で成立)。pointer を受ける窓にだけ見せる。
    double_click: Option<(f32, f32)>,
    double_click_press: Option<(f32, f32)>,
    /// このフレームの press を受けた、focus を持つ窓。背景と、focus を持たない窓なら `None`。
    pressed: Option<WidgetId>,
}

impl FloatingFrame {
    pub(crate) fn drawing(&self) -> Option<WidgetId> {
        self.drawing
    }

    /// `pos` にある窓のうち一番上のもの。
    fn top_at(&self, (x, y): (f32, f32)) -> Option<WidgetId> {
        self.regions
            .iter()
            .enumerate()
            .filter(|(_, region)| region.rect.contains(x, y))
            .max_by_key(|(order, region)| (region.exclusive, *order))
            .map(|(_, region)| region.id)
    }

    /// 背景を描いていて、その pointer が窓の予約で隠れている。
    pub(crate) fn background_masked(&self) -> bool {
        self.masked && self.drawing.is_none()
    }

    /// `region` が属する、focus を持つ窓。
    fn focus_window_of(&self, region: WidgetId) -> Option<WidgetId> {
        self.regions.iter().find(|r| r.id == region)?.focus_window
    }

    /// いま中身を描いている、focus を持つ窓。
    pub(crate) fn drawing_window(&self) -> Option<WidgetId> {
        self.focus_window_of(self.drawing?)
    }

    /// focus を持つ窓 `window` が、このフレームに出ているか。
    pub(crate) fn is_window_shown(&self, window: WidgetId) -> bool {
        self.regions.iter().any(|r| r.focus_window == Some(window))
    }
}

/// pointer を受ける「窓」としての、背景が開いた popup。
fn background_popup_id() -> WidgetId {
    WidgetId::ROOT.child(b"floating_background_popup")
}

/// このフレームの pointer の配り先。
#[derive(Debug, Clone, Copy)]
struct Routing {
    /// pointer を受ける窓。`None` = どの窓のものでもない (背景の上にあって、どの窓も
    /// 押したままのボタンを持っていない) ので、全部の窓が従来どおり raw pointer を読む。
    owner: Option<WidgetId>,
    /// このフレームに release と次の press が両方入り、ボタンの持ち主が替わったときの前の持ち主。
    /// release だけを見せる (見せないと、その窓のドラッグが終わらないまま残る)。
    released: Option<WidgetId>,
}

/// 押したままのボタンを持っている窓 (フレームをまたいで残す)。押し始めた位置にあった一番上の窓で、
/// 背景で押し始めた / 押していないなら `None`。
#[derive(Debug, Default)]
struct FloatingPress(Option<WidgetId>);

fn floating_press_id() -> WidgetId {
    WidgetId::ROOT.child(b"floating_press")
}

/// [`Ui::reserve_floating_region`] に `id` で予約した窓の widget id ([`Ui::focused_floating_window`] と比べる)。
#[must_use]
pub fn floating_window_id(id: impl Hash) -> WidgetId {
    WidgetId::ROOT.child((b"floating_region", &id))
}

impl<'a, M: ?Sized + 'static> Ui<'a, M> {
    /// floating window が、 **自分の rect 分だけ** 背後の pointer を占有するための予約 (module doc)。
    /// `open_overlay` (= 開いている間、 背景全体の pointer を mask する capture_input modal) と違い、
    /// pointer が `rect` の **外** にある間は背景 widget を通常どおり操作できる。
    ///
    /// `id` は窓ごとに固定の値で、 [`Ui::with_floating_region`] に同じものを渡す。
    ///
    /// 真のモーダル (`modal_capturing`) が開いている間は pointer を占有しない (モーダルが優先し、
    /// 窓はその背後で inert)。
    pub fn reserve_floating_region(&mut self, id: impl Hash, rect: Rect) {
        self.reserve_floating(floating_window_id(id), rect, false);
    }

    /// [`Ui::reserve_floating_region`] の、 **他の floating window も全部遮る** 版。 窓の外へはみ出す
    /// 一覧を開いている間や、 処理中で画面全体を触らせない間に、 画面全体を `rect` にして使う
    /// (予約の順が後の窓も、 この窓より下として扱う)。 開いている一覧の有無は
    /// [`Ui::floating_region_has_popup`] で分かる。
    pub fn reserve_floating_region_exclusive(&mut self, id: impl Hash, rect: Rect) {
        self.reserve_floating(floating_window_id(id), rect, true);
    }

    /// 予約した `id` を、focus を持つ窓 `window` の一部にする。窓そのものなら同じ id、窓の外にはみ出す掴み所や自前の
    /// メニューなら、持ち主の窓の id を渡す。
    ///
    /// 予約のたび (毎フレーム) に呼ぶ。呼ばない窓は、押しても背景を押したのと同じになる。
    pub fn floating_region_takes_focus(&mut self, id: impl Hash, window: impl Hash) {
        let id = floating_window_id(id);
        let region = self.floating.regions.iter_mut().find(|r| r.id == id);
        debug_assert!(region.is_some(), "予約してから呼ぶ");
        if let Some(region) = region {
            region.focus_window = Some(floating_window_id(window));
        }
    }

    /// このフレームに押された (左右どちらのボタンでも)、focus を持つ窓の id。窓を描いた後に読む。
    #[must_use]
    pub fn pressed_floating_window(&self) -> Option<WidgetId> {
        self.floating.pressed
    }

    /// `id` の窓の中で開いた popup (一覧やメニュー) があるか。窓の外へはみ出すので、開いている間は
    /// [`Ui::reserve_floating_region_exclusive`] で予約する。
    #[must_use]
    pub fn floating_region_has_popup(&self, id: impl Hash) -> bool {
        let wid = floating_window_id(id);
        self.open_popups.values().any(|p| p.window == Some(wid))
    }

    fn reserve_floating(&mut self, id: WidgetId, rect: Rect, exclusive: bool) {
        debug_assert!(self.floating.routing.is_none(), "floating window の予約は、どの窓を描くよりも前に済ませる");
        self.floating.regions.push(FloatingRegion { id, rect, exclusive, focus_window: None });
        let under_pointer = self.pointer_raw.pos.is_some_and(|(x, y)| rect.contains(x, y));
        if self.modal_capturing || !under_pointer || self.over_background_popup() {
            return;
        }
        self.pointer = masked_pointer(self.pointer_raw);
        self.floating.masked = true;
        // `pending_secondary_click` / `pending_double_click` は **生 pointer 由来**
        // (フレーム冒頭で `pointer_raw` から算出) なので、`self.pointer` を mask
        // しただけでは素通りする。落とさないと予約領域の上で右クリックした瞬間に
        // 背景 widget が context menu を開いてしまい、その popup は mask された
        // pointer しか読めないので **item も outside-click も効かない**
        // = 消せないメニューが居座る (daw_01 r.md #54 レビューで発覚。全画面を
        // 予約する用途で初めて表面化した)。
        let inside = |p: &Option<(f32, f32)>| p.is_some_and(|(x, y)| rect.contains(x, y));
        if inside(self.pending_secondary_click) {
            *self.pending_secondary_click = None;
        }
        if inside(self.pending_double_click) {
            self.floating.double_click = self.pending_double_click.take();
        }
        if inside(self.pending_double_click_press) {
            self.floating.double_click_press = self.pending_double_click_press.take();
        }
    }

    /// `pos` が、いま描いているものより手前の floating window の下に隠れているか (ファイルの drag は pointer を通らない)。
    pub(crate) fn under_floating_window(&self, pos: (f32, f32)) -> bool {
        !self.modal_capturing && self.floating.top_at(pos).is_some_and(|top| Some(top) != self.floating.drawing)
    }

    /// pointer が、背景の開いた popup の上にあるか (窓が押したままのボタンを持っている間は、その窓が優先)。
    fn over_background_popup(&mut self) -> bool {
        let Some((x, y)) = self.pointer_raw.pos else { return false };
        if !self.open_popups.values().any(|p| p.window.is_none() && p.anchor.contains(x, y)) {
            return false;
        }
        let pressing = self.pointer_raw.primary_just_pressed;
        let FloatingPress(held) = self.widget_state(floating_press_id());
        pressing || held.is_none_or(|h| h == background_popup_id())
    }

    /// [`Ui::reserve_floating_region`] とペア。 floating window 自身の描画をこの closure 内で行う。
    /// 窓の中の widget は **raw pointer** を読む (背後 mask を一時解除) ので drag / click / scroll が
    /// 効く。 ただし pointer が自分より上の窓の下に隠れているとき、 別の窓が押したままのボタンを
    /// 持っているときは受けない (module doc)。 真のモーダル中は解除しない (窓はモーダルの背後で
    /// 操作不可のまま)。
    pub fn with_floating_region<R>(&mut self, id: impl Hash, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved = self.pointer;
        let wid = floating_window_id(id);
        let mut owns = false;
        if !self.modal_capturing {
            let routing = self.floating_routing();
            let raw = self.pointer_raw;
            owns = routing.owner == Some(wid);
            self.pointer = if routing.owner.is_none() && self.hit_clip.is_some() {
                // スクロールする領域の中に描く窓 (改名の入力欄など): 領域の外の press は clip 済みのまま読む。
                saved
            } else if owns || routing.owner.is_none() {
                raw
            } else if routing.released == Some(wid) {
                PointerFrame { primary_just_pressed: false, primary_pressed: false, ..raw }
            } else {
                masked_pointer(raw)
            };
        }
        let outer = self.floating.drawing.replace(wid);
        if owns {
            self.swap_floating_double_clicks();
        }
        let r = f(self);
        if owns {
            self.swap_floating_double_clicks();
        }
        self.floating.drawing = outer;
        self.pointer = saved;
        r
    }

    /// 背景から隠したダブルクリックと、いま widget が読むものを入れ替える (窓に入るときと出るとき)。
    fn swap_floating_double_clicks(&mut self) {
        std::mem::swap(self.pending_double_click, &mut self.floating.double_click);
        std::mem::swap(self.pending_double_click_press, &mut self.floating.double_click_press);
    }

    /// このフレームの pointer の配り先。 フレームに 1 回だけ決める。
    fn floating_routing(&mut self) -> Routing {
        if let Some(routing) = self.floating.routing {
            return routing;
        }
        let raw = self.pointer_raw;
        let top = if self.over_background_popup() { Some(background_popup_id()) } else { raw.pos.and_then(|pos| self.floating.top_at(pos)) };
        let FloatingPress(held) = self.widget_state(floating_press_id());
        let mut released = None;
        if raw.primary_just_pressed {
            // release も同じフレームに入っていて、 前の持ち主が居た = 離してすぐ押し直した。
            if raw.primary_just_released {
                released = held.filter(|prev| Some(*prev) != top);
            }
            *held = top;
        } else if !raw.primary_pressed && !raw.primary_just_released {
            *held = None;
        }
        let routing = Routing { owner: held.or(top), released };
        self.floating.routing = Some(routing);
        if raw.primary_just_pressed || raw.secondary_just_pressed {
            self.floating.pressed = routing.owner.and_then(|owner| self.floating.focus_window_of(owner));
        }
        routing
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use daw_ui_platform::PhysicalSize;
    use daw_ui_renderer::{Rect, Scene};

    use crate::input::{FrameInput, PointerFrame};
    use crate::ui::UiHost;

    /// 下の窓 (先に予約)。
    const LOWER: Rect = Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };
    /// 上の窓 (後に予約)。`LOWER` と x = 60..100 で重なる。
    const UPPER: Rect = Rect { x: 60.0, y: 0.0, w: 100.0, h: 100.0 };

    /// 1 フレームぶん: 背景・下の窓・上の窓が、それぞれ受け取った pointer を返す。
    /// `lower_exclusive` = 下の窓を「他の窓も全部遮る」予約にする (画面全体)。
    fn frame(host: &mut UiHost<()>, pointer: PointerFrame, lower_exclusive: bool) -> [PointerFrame; 3] {
        let mut scene = Scene::new();
        let seen = Cell::new([PointerFrame::default(); 3]);
        let input = FrameInput { pointer, ..FrameInput::default() };
        let screen = PhysicalSize { width: 400, height: 400 };
        let _ = host.frame_to_edits(&(), &mut scene, screen, input, |(), ui| {
            if lower_exclusive {
                ui.reserve_floating_region_exclusive("lower", Rect { x: 0.0, y: 0.0, w: 400.0, h: 400.0 });
            } else {
                ui.reserve_floating_region("lower", LOWER);
            }
            ui.reserve_floating_region("upper", UPPER);
            let background = ui.pointer();
            let lower = ui.with_floating_region("lower", |ui| ui.pointer());
            let upper = ui.with_floating_region("upper", |ui| ui.pointer());
            seen.set([background, lower, upper]);
        });
        seen.get()
    }

    fn press_at(pos: (f32, f32)) -> PointerFrame {
        PointerFrame { pos: Some(pos), primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() }
    }

    fn held_at(pos: (f32, f32)) -> PointerFrame {
        PointerFrame { pos: Some(pos), primary_pressed: true, ..PointerFrame::default() }
    }

    fn release_at(pos: (f32, f32)) -> PointerFrame {
        PointerFrame { pos: Some(pos), primary_just_released: true, ..PointerFrame::default() }
    }

    /// 重なった所の press は上の窓だけに届く (下の窓にも背景にも届かない)。
    #[test]
    fn overlap_press_reaches_only_the_upper_window() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let [background, lower, upper] = frame(&mut host, press_at((80.0, 50.0)), false);
        assert!(!background.primary_just_pressed && background.pos.is_none());
        assert!(!lower.primary_just_pressed && lower.pos.is_none(), "下の窓には届かない");
        assert!(upper.primary_just_pressed, "上の窓には届く");
    }

    /// 重なっていない所は、それぞれの窓に届く。
    #[test]
    fn non_overlapping_parts_reach_their_own_window() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let [_, lower, upper] = frame(&mut host, press_at((20.0, 50.0)), false);
        assert!(lower.primary_just_pressed);
        assert!(!upper.primary_just_pressed);
        let mut host: UiHost<()> = UiHost::no_redraw();
        let [_, lower, upper] = frame(&mut host, press_at((140.0, 50.0)), false);
        assert!(!lower.primary_just_pressed);
        assert!(upper.primary_just_pressed);
    }

    /// 下の窓で押し始めたドラッグは、上の窓の上を通っても下の窓が持ち続け、release も下の窓に届く。
    /// 通り道の上の窓は何も受けない。離した次のフレームからは、また上の窓が受ける。
    #[test]
    fn press_stays_with_the_window_it_started_in() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let [_, lower, _] = frame(&mut host, press_at((20.0, 50.0)), false);
        assert!(lower.primary_just_pressed);

        let [_, lower, upper] = frame(&mut host, held_at((80.0, 50.0)), false);
        assert_eq!(lower.pos, Some((80.0, 50.0)), "ドラッグ中の位置は下の窓に届き続ける");
        assert!(upper.pos.is_none(), "通り道の上の窓は受けない");

        let [_, lower, upper] = frame(&mut host, release_at((80.0, 50.0)), false);
        assert!(lower.primary_just_released, "release は押し始めた窓に届く");
        assert!(!upper.primary_just_released);

        let hover = PointerFrame { pos: Some((80.0, 50.0)), ..PointerFrame::default() };
        let [_, lower, upper] = frame(&mut host, hover, false);
        assert!(lower.pos.is_none());
        assert_eq!(upper.pos, Some((80.0, 50.0)));
    }

    /// pointer が背景の上なら、背景も全部の窓も raw pointer を読む (窓の外へのホバーなどは従来どおり)。
    /// 背景で押し始めたドラッグが窓の上を通ると、背景は受けず、その位置の一番上の窓が受ける。
    #[test]
    fn pointer_over_background_reaches_everything() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let [background, lower, upper] = frame(&mut host, press_at((300.0, 300.0)), false);
        assert!(background.primary_just_pressed && lower.primary_just_pressed && upper.primary_just_pressed);

        let [background, lower, upper] = frame(&mut host, held_at((80.0, 50.0)), false);
        assert!(background.pos.is_none());
        assert!(lower.pos.is_none());
        assert_eq!(upper.pos, Some((80.0, 50.0)));
    }

    /// 背景の開いた popup が窓に重なった所は popup が受け、窓は受けない。窓の、popup の外を押すと popup は閉じ、
    /// その押しは窓に届かない。
    #[test]
    fn background_popup_is_above_the_windows() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let popup = Rect { x: 20.0, y: 20.0, w: 30.0, h: 30.0 };
        let run = |host: &mut UiHost<()>, pointer: PointerFrame, open: bool| {
            let mut scene = Scene::new();
            let seen = Cell::new((None, false, false));
            let input = FrameInput { pointer, ..FrameInput::default() };
            let _ = host.frame_to_edits(&(), &mut scene, PhysicalSize { width: 400, height: 400 }, input, |(), ui| {
                ui.reserve_floating_region("lower", LOWER);
                if open {
                    ui.open_popup("menu", popup, true);
                }
                let in_popup = Cell::new(None);
                ui.popup_layer("menu", |ui| in_popup.set(Some(ui.pointer().primary_just_pressed)));
                let window = ui.with_floating_region("lower", |ui| ui.pointer().primary_just_pressed);
                seen.set((in_popup.get(), window, ui.has_open_popups()));
            });
            seen.get()
        };
        let _ = run(&mut host, PointerFrame::default(), true);
        assert_eq!(run(&mut host, press_at((30.0, 30.0)), false), (Some(true), false, true), "popup の項目が受ける");
        let _ = run(&mut host, release_at((30.0, 30.0)), false);
        assert_eq!(run(&mut host, press_at((80.0, 80.0)), false), (None, false, false), "外を押すと閉じるだけ");
        let _ = run(&mut host, release_at((80.0, 80.0)), false);
        assert_eq!(run(&mut host, press_at((80.0, 80.0)), false), (None, true, false));
    }

    /// 離してすぐ別の窓を押し直したのが 1 フレームに入っても、前の持ち主には release が届く。
    #[test]
    fn previous_owner_sees_the_release_when_the_press_moves_on() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let _ = frame(&mut host, press_at((20.0, 50.0)), false);
        let both = PointerFrame { primary_just_released: true, ..press_at((140.0, 50.0)) };
        let [_, lower, upper] = frame(&mut host, both, false);
        assert!(lower.primary_just_released && !lower.primary_just_pressed && !lower.primary_pressed);
        assert!(upper.primary_just_pressed);
    }

    /// 「他の窓も全部遮る」予約は、予約の順が後の窓よりも上になる。
    #[test]
    fn exclusive_region_outranks_later_windows() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let [background, lower, upper] = frame(&mut host, press_at((140.0, 50.0)), true);
        assert!(background.pos.is_none());
        assert!(lower.primary_just_pressed, "全体を予約した窓が受ける");
        assert!(!upper.primary_just_pressed && upper.pos.is_none(), "後から予約した窓でも受けない");
    }

    /// 窓の上へ落としたファイルは、背景には届かず、その窓には届く。
    #[test]
    fn a_file_dropped_on_a_window_does_not_reach_the_background() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let screen = PhysicalSize { width: 400, height: 400 };
        let all = Rect { x: 0.0, y: 0.0, w: 400.0, h: 400.0 };
        for (pos, expected) in [((20.0, 50.0), (false, true)), ((300.0, 50.0), (true, false))] {
            let seen = Cell::new((false, false));
            let file_drop = Some(crate::input::DroppedFiles { paths: vec!["a.wav".into()], position: pos });
            let input = FrameInput { file_drop, ..FrameInput::default() };
            let _ = host.frame_to_edits(&(), &mut Scene::new(), screen, input, |(), ui| {
                ui.reserve_floating_region("lower", LOWER);
                let background = ui.take_file_drop_in_rect(all).is_some();
                let window = ui.with_floating_region("lower", |ui| ui.take_file_drop_in_rect(LOWER).is_some());
                seen.set((background, window));
            });
            assert_eq!(seen.get(), expected);
        }
    }

    /// 窓の上のダブルクリックは背景には見えず、その窓の中の widget に届く。
    #[test]
    fn double_click_reaches_the_window_but_not_the_background() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let screen = PhysicalSize { width: 400, height: 400 };
        let seen = Cell::new((false, false));
        for _ in 0..2 {
            let pointer = PointerFrame { primary_just_released: true, ..press_at((20.0, 50.0)) };
            let input = FrameInput { pointer, ..FrameInput::default() };
            let _ = host.frame_to_edits(&(), &mut Scene::new(), screen, input, |(), ui| {
                ui.reserve_floating_region("lower", LOWER);
                let background = ui.take_double_click_press_in_rect(LOWER).is_some();
                let window = ui.with_floating_region("lower", |ui| ui.take_double_click_press_in_rect(LOWER).is_some());
                seen.set((background, window));
            });
        }
        assert_eq!(seen.get(), (false, true));
    }
}
