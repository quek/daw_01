//! クリップの端の fade: 線、掴む正方形、それを引くドラッグ。
//!
//! 線は掛かるゲイン ([`EventFade::gain_at`]) そのもので、中身の領域の下端が無音、上端がそのままの大きさ。波形の上に描く。
//! 線は曲の状態なので cached の層に、正方形はマウスが乗っているクリップにだけ cached の外で描く。引いているクリップは、線も
//! 途中経過の形で cached の外に描く (両方描くと、離すまで元の線との 2 重線になる)。

use common::audio_render::fade_curve_at;
use common::curve::arc_through;
use common::model::{EventFade, FadeCurve};
use common::snap::CLICK_SLOP_PX;
use daw_ui_core::{Palette, polyline};

use crate::widgets::release_rewind::{RewindAxes, accept_release_pos};
use super::*;

/// 掴む正方形の大きさ (px)。
const GRIP_PX: f32 = 12.0;
/// これより狭いクリップには正方形を出さない (px)。端のリサイズと、中央の移動が掴めなくなる。線は出す。
const MIN_W_FOR_GRIPS_PX: f32 = 32.0;
const LINE_PX: f32 = 1.0;
/// 線の真ん中を下端から上端まで動かす縦の量の下限 (px)。行が低くても、ここまでは細かく曲げられる。
const MIN_BEND_TRAVEL_PX: f32 = 80.0;

/// 1 つの event の fade を描く面。
struct Face<'a> {
    /// event の見えている範囲のうち、中身の領域 (クリップ名の帯の下)。
    rect: Rect,
    map: ContentMap,
    fade: &'a EventFade,
}

impl<'a> Face<'a> {
    fn new(clip_rect: Rect, map: ContentMap, fade: &'a EventFade, style: &ArrangementStyle) -> Self {
        // 行が低くて名前の帯の下に正方形が入らなければ、クリップの高さ全部を使う。
        let inset = clip_content_inset_top(style);
        let inset = if clip_rect.h - inset >= GRIP_PX { inset } else { 0.0 };
        let x = map.x(fade.start_in_clip_beats);
        let w = map.w(fade.len_beats).min(clip_rect.x + clip_rect.w - x).max(0.0);
        Self { rect: Rect { x, y: clip_rect.y + inset, w, h: clip_rect.h - inset }, map, fade }
    }

    /// event の頭から `beat` 拍の画面 x。
    fn x(&self, beat: f64) -> f32 {
        self.map.x(self.fade.start_in_clip_beats + beat)
    }

    /// 端 `edge` の線のうち、画面の `left`..`right` に入る部分。fade が無ければ空。
    ///
    /// 両端の fade が重なる所の線は 2 つの積 (鳴るのも積)。重なった所は頭の側の線に入れる。
    fn line(&self, edge: FadeEdge, (left, right): (f32, f32)) -> Vec<(f32, f32)> {
        let len = self.fade.len_beats;
        let head = self.fade.visible_beats(FadeEdge::In);
        let (from, to) = match edge {
            FadeEdge::In => (0.0, head),
            FadeEdge::Out => ((len - self.fade.visible_beats(FadeEdge::Out)).max(head), len),
        };
        let beat = |x: f32| (f64::from(x) - self.map.origin_x) / self.map.px_per_beat - self.fade.start_in_clip_beats;
        let (from, to) = (from.max(beat(left)), to.min(beat(right)));
        if self.map.w(to - from) <= 0.5 {
            return Vec::new();
        }
        let y = |u: f64| self.rect.y + self.rect.h * (1.0 - self.fade.gain_at(from + (to - from) * u));
        let mut line = vec![(self.x(from), y(0.0))];
        polyline::flatten(y, line[0], (self.x(to), y(1.0)), &mut line);
        line
    }

    /// 端 `edge` の掴む正方形: ランプがフルになる所。fade が無ければ event の角。
    fn grip(&self, edge: FadeEdge) -> Rect {
        let beats = self.fade.visible_beats(edge);
        let x = match edge {
            FadeEdge::In => self.x(beats).min(self.rect.x + self.rect.w - GRIP_PX),
            FadeEdge::Out => self.x(self.fade.len_beats - beats) - GRIP_PX,
        };
        Rect { x: x.max(self.rect.x), y: self.rect.y, w: GRIP_PX, h: GRIP_PX }
    }
}

/// 2 つの正方形を描く順 (後ろが手前)。重なったら長いほうが手前 (長さ 0 の側が、伸びている側を隠さない)。
fn stacking(fade: &EventFade) -> [FadeEdge; 2] {
    if fade.visible_beats(FadeEdge::In) > fade.visible_beats(FadeEdge::Out) {
        [FadeEdge::Out, FadeEdge::In]
    } else {
        [FadeEdge::In, FadeEdge::Out]
    }
}

/// 画面に出ている、fade の口を持つクリップ (音声・映像・画像・字幕)。
struct ShownClip<'a> {
    key: ClipKey,
    fades: &'a [ClipEventFade],
    rect: Rect,
    map: ContentMap,
    /// 実際に塗られている色。
    fill: Color,
}

/// 描く順。
fn shown_clips<'a>(layout: LaneLayout<'a>) -> impl Iterator<Item = ShownClip<'a>> {
    let LaneLayout { view, lanes, style, .. } = layout;
    layout.tracks.iter().zip(layout.tops).flat_map(move |(t, &top)| {
        let row_h = effective_track_row_h(t, view.track_row_h);
        let row_shown = top + row_h >= lanes.y && top <= lanes.y + lanes.h;
        t.clips.iter().filter(move |c| row_shown && !c.fades.is_empty()).filter_map(move |c| {
            let rect = clip_to_rect(top, row_h, c, view, lanes);
            (rect.x + rect.w >= lanes.x && rect.x <= lanes.x + lanes.w).then(|| ShownClip {
                key: ClipKey { track_id: t.id, clip_id: c.id },
                fades: &c.fades,
                rect,
                map: content_map(c, view, lanes),
                fill: clip_effective_fill(c, t.kind, style),
            })
        })
    })
}

impl ShownClip<'_> {
    fn draw_lines<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        fades: &[ClipEventFade],
        lanes: Rect,
        style: &ArrangementStyle,
    ) {
        let (ink, backing) = fade_colors_for(hctx.palette(), style, self.fill, style.bg);
        // 線の太さぶんだけ外まで。
        let span = (lanes.x - 4.0, lanes.x + lanes.w + 4.0);
        for f in fades {
            let face = Face::new(self.rect, self.map, &f.fade, style);
            for edge in [FadeEdge::In, FadeEdge::Out] {
                let line = face.line(edge, span);
                if line.is_empty() {
                    continue;
                }
                // 波形の上でも縁が立つよう、逆の極性で一回り太く敷く。
                hctx.push_lines(curve::line_batch(&line, backing, LINE_PX + 2.0, self.rect));
                hctx.push_lines(curve::line_batch(&line, ink, LINE_PX, self.rect));
            }
        }
    }

    fn draw_grips<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        fades: &[ClipEventFade],
        style: &ArrangementStyle,
    ) {
        if self.rect.w < MIN_W_FOR_GRIPS_PX {
            return;
        }
        let (ink, backing) = fade_colors_for(hctx.palette(), style, self.fill, style.bg);
        for f in fades {
            let face = Face::new(self.rect, self.map, &f.fade, style);
            for r in stacking(&f.fade).map(|edge| face.grip(edge)) {
                push_filled_rect(hctx, r, backing);
                push_filled_rect(hctx, Rect { x: r.x + 1.0, y: r.y + 1.0, w: r.w - 2.0, h: r.h - 2.0 }, ink);
            }
        }
    }

    /// `pos` にある正方形。
    fn grip_at(&self, (x, y): (f32, f32), style: &ArrangementStyle) -> Option<(&ClipEventFade, FadeEdge)> {
        if self.rect.w < MIN_W_FOR_GRIPS_PX {
            return None;
        }
        self.fades.iter().rev().find_map(|f| {
            let face = Face::new(self.rect, self.map, &f.fade, style);
            let [below, above] = stacking(&f.fade);
            [above, below].into_iter().find(|edge| face.grip(*edge).contains(x, y)).map(|edge| (f, edge))
        })
    }
}

/// fade の線と正方形の (前景色, 裏打ち色)。
///
/// fade はクリップの色の上にも波形の上にも乗るので、1 色だと下地しだいで消える。前景は背景の明るさから選び、裏打ちは
/// その逆の極性にする。
pub(super) fn fade_colors_for(
    p: &Palette,
    style: &ArrangementStyle,
    clip_bg: Color,
    lane_bg: Color,
) -> (Color, Color) {
    let bg = daw_ui_core::color::composite_over(clip_bg, lane_bg);
    let (light, dark) = (style.audio_fade_overlay_color, style.audio_fade_overlay_color_dark);
    if p.ink_for(bg) == p.ink_on_bright { (dark, light) } else { (light, dark) }
}

/// 全部のクリップの線 (`dragged` = 引いているクリップは除く)。
pub(super) fn draw_lines<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    f: &ArrangementFrame<'_>,
    dragged: Option<ClipKey>,
) {
    for clip in shown_clips(LaneLayout::of(f)).filter(|c| Some(c.key) != dragged) {
        clip.draw_lines(hctx, clip.fades, f.lanes, f.style);
    }
}

/// cached の外: 引いているクリップの途中経過。引いていなければ、マウスが乗っているクリップの正方形。
///
/// 引いている間は指がクリップの外へ出るので、乗っているかどうかでは決めない。
pub(super) fn draw_overlay<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    f: &ArrangementFrame<'_>,
    hovered: Option<ClipKey>,
    drag: Option<&FadeDrag>,
) {
    let Some(key) = drag.map(|d| d.clip).or(hovered) else { return };
    let Some(clip) = shown_clips(LaneLayout::of(f)).find(|c| c.key == key) else { return };
    // 左へはみ出したクリップの正方形が、トラックの見出しに乗らないように。
    hctx.with_clip_rect(f.lanes, |hctx| {
        let Some(drag) = drag else {
            clip.draw_grips(hctx, clip.fades, f.style);
            return;
        };
        let fades = drag.preview(clip.fades, f.beat_per_px);
        clip.draw_lines(hctx, &fades, f.lanes, f.style);
        clip.draw_grips(hctx, &fades, f.style);
        if drag.pull.is_none() {
            drag.draw_hint(hctx, &clip, f.lanes, f.style);
        }
    });
}

/// 正方形を引く向き。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pull {
    /// 横: 長さ。
    Length,
    /// 縦: 曲がり。
    Bend,
}

/// 離したときに書き込む変更。
#[derive(Clone, Copy, Debug, PartialEq)]
enum FadeEdit {
    Beats(f64),
    Curve(FadeCurve),
}

/// 正方形を引いている間の session。確定は離したときに 1 回 ([`Self::commit`])。
#[derive(Clone, Copy, Debug)]
pub(super) struct FadeDrag {
    pub clip: ClipKey,
    /// 掴んだ event (`ClipEventFade::event_index`) と、その端。
    event: u32,
    edge: FadeEdge,
    /// 掴んだときの fade。
    anchor: EventFade,
    /// 線の真ん中を下端から上端まで動かす縦の量 (px)。
    bend_travel_px: f32,
    press: (f32, f32),
    last: (f32, f32),
    /// 最初に動いた向きで決まり、離すまで変わらない。`None` = まだクリックのうち。
    pull: Option<Pull>,
}

impl FadeDrag {
    /// `pos` の正方形を掴む。
    pub(super) fn grab(layout: LaneLayout<'_>, pos: (f32, f32)) -> Option<Self> {
        if !layout.lanes.contains(pos.0, pos.1) {
            return None;
        }
        // 重なったクリップは、後ろに描いた方。
        let grabbed = |clip: ShownClip<'_>| {
            let (f, edge) = clip.grip_at(pos, layout.style)?;
            let face = Face::new(clip.rect, clip.map, &f.fade, layout.style);
            Some(Self {
                clip: clip.key,
                event: f.event_index,
                edge,
                anchor: f.fade,
                bend_travel_px: face.rect.h.max(MIN_BEND_TRAVEL_PX),
                press: pos,
                last: pos,
                pull: None,
            })
        };
        shown_clips(layout).filter_map(grabbed).last()
    }

    /// 指が `pos` に来た。離したフレームは、位置が押した所へ巻き戻ることがある。
    pub(super) fn follow(&mut self, pos: (f32, f32), is_release: bool) {
        if accept_release_pos(is_release, RewindAxes::BothExact { cur: pos, anchor: self.press }) {
            self.last = pos;
        }
        let (dx, dy) = self.moved_px();
        if self.pull.is_none() && dx.abs().max(dy.abs()) >= CLICK_SLOP_PX {
            // まだ fade が無ければ曲げる線も無いので、どちらへ動いても長さ。
            let bends = self.anchor.visible_beats(self.edge) > 0.0 && dy.abs() > dx.abs();
            self.pull = Some(if bends { Pull::Bend } else { Pull::Length });
        }
    }

    fn moved_px(&self) -> (f32, f32) {
        (self.last.0 - self.press.0, self.last.1 - self.press.1)
    }

    /// いま離したら書き込む変更。元のままなら `None`。
    fn edit(&self, beat_per_px: f64) -> Option<FadeEdit> {
        let (dx, dy) = self.moved_px();
        match self.pull? {
            Pull::Length => {
                let inward = match self.edge {
                    FadeEdge::In => dx,
                    FadeEdge::Out => -dx,
                };
                let before = self.anchor.visible_beats(self.edge);
                let beats = (before + f64::from(inward) * beat_per_px).clamp(0.0, self.anchor.len_beats.max(0.0));
                ((beats - before).abs() >= 1e-6).then_some(FadeEdit::Beats(beats))
            }
            // 線の真ん中が指と同じ向きへ動く: 上へ引けばふくらみ、下へ引けば同じだけへこむ (どちらの端でも)。
            Pull::Bend => (dy != 0.0).then(|| {
                let middle = fade_curve_at(0.5, self.anchor.curve(self.edge)) - dy / self.bend_travel_px;
                FadeEdit::Curve(FadeCurve::Arc { bend: arc_through(0.5, f64::from(middle)) })
            }),
        }
    }

    /// `fades` (掴んだクリップの全部) に、途中経過を重ねたもの。
    fn preview(&self, fades: &[ClipEventFade], beat_per_px: f64) -> Vec<ClipEventFade> {
        let edited = match self.edit(beat_per_px) {
            Some(FadeEdit::Beats(beats)) => self.anchor.with_beats(self.edge, beats),
            Some(FadeEdit::Curve(curve)) => self.anchor.with_curve(self.edge, curve),
            None => self.anchor,
        };
        let shown = |f: &ClipEventFade| if f.event_index == self.event { ClipEventFade { fade: edited, ..*f } } else { *f };
        fades.iter().map(shown).collect()
    }

    /// 離した。
    pub(super) fn commit(&self, beat_per_px: f64) -> Option<AppEvent> {
        let target = ClipEventRef { clip: self.clip, event: self.event };
        Some(match self.edit(beat_per_px)? {
            FadeEdit::Beats(beats) => AppEvent::SetRunFadeBeats { target, edge: self.edge, beats },
            FadeEdit::Curve(curve) => AppEvent::SetRunFadeCurve { target, edge: self.edge, curve },
        })
    }

    /// 押しただけのとき、引く向きで何が変わるかを、正方形のすぐ上に出す。クリップより長くてよい。
    fn draw_hint<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        clip: &ShownClip<'_>,
        lanes: Rect,
        style: &ArrangementStyle,
    ) {
        let bendable = self.anchor.visible_beats(self.edge) > 0.0;
        let text = if bendable { "横に引くと長さ、縦に引くと曲がり" } else { "横に引くと長さ" };
        let font_size = style.clip_text_size;
        let line_height = font_size * 1.2;
        let grip = Face::new(clip.rect, clip.map, &self.anchor, style).grip(self.edge);
        let (w, h) = (hctx.ui_mut().measure_text(text, font_size) + 8.0, line_height + 4.0);
        let x = (grip.x + (grip.w - w) * 0.5).min(lanes.x + lanes.w - w).max(lanes.x);
        let chip = Rect { x, y: (grip.y - h - 4.0).max(lanes.y), w, h };
        let p = hctx.palette();
        hctx.push_rect(RectCommand::uniform_radius(chip, p.scrim, 3.0));
        hctx.push_text(GlyphArea {
            text: Arc::from(text),
            left: chip.x + 4.0,
            top: chip.y + 2.0,
            font_size,
            line_height,
            color: p.ink_on_dark,
            clip_rect: Some(chip),
            ..GlyphArea::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{clip, test_lanes, test_view, track};
    use super::*;

    fn style() -> ArrangementStyle {
        ArrangementStyle::from_theme(&crate::theme::Theme::builtin("dark").unwrap())
    }

    /// 4 拍、直線の fade。
    fn fade(fade_in_beats: f64, fade_out_beats: f64) -> EventFade {
        EventFade {
            start_in_clip_beats: 0.0,
            len_beats: 4.0,
            fade_in_beats,
            fade_out_beats,
            fade_in_curve: FadeCurve::Linear,
            fade_out_curve: FadeCurve::Linear,
            fade_in_lead_beats: 0.0,
            fade_out_trail_beats: 0.0,
        }
    }

    /// 1 拍 = 40 px、画面の左上から始まる 4 拍のクリップ。高さは名前の帯 + 100 px。
    const MAP: ContentMap = ContentMap { origin_x: 0.0, px_per_beat: 40.0 };

    fn clip_rect(style: &ArrangementStyle) -> Rect {
        Rect { x: 0.0, y: 0.0, w: 160.0, h: 100.0 + clip_content_inset_top(style) }
    }

    fn face<'a>(fade: &'a EventFade, style: &ArrangementStyle) -> Face<'a> {
        Face::new(clip_rect(style), MAP, fade, style)
    }

    /// 線の `x` での高さ (0 = 無音、1 = フル)。
    fn height(face: &Face<'_>, x: f32) -> f32 {
        let span = (-1e6, 1e6);
        let lines = [face.line(FadeEdge::In, span), face.line(FadeEdge::Out, span)];
        let y = lines.iter().flat_map(|l| l.windows(2)).find_map(|w| {
            let (a, b) = (w[0], w[1]);
            (a.0 <= x && x <= b.0).then(|| a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0))
        });
        1.0 - (y.expect("線がある") - face.rect.y) / face.rect.h
    }

    #[track_caller]
    fn near(got: f32, want: f32) {
        assert!((got - want).abs() < 0.01, "{got} ではなく {want}");
    }

    /// 頭は左下の無音から上がり、尻は右下の無音へ下がる。重なった所は 2 つの積 (鳴るのと同じ)。
    #[test]
    fn the_line_is_the_gain_that_is_heard() {
        let style = style();
        let f = fade(1.0, 2.0);
        for (x, want) in [(0.0, 0.0), (20.0, 0.5), (40.0, 1.0), (80.0, 1.0), (120.0, 0.5), (160.0, 0.0)] {
            near(height(&face(&f, &style), x), want);
        }
        let crossed = fade(3.0, 3.0);
        for (x, want) in [(20.0, 0.5 / 3.0), (80.0, 4.0 / 9.0), (140.0, 0.5 / 3.0)] {
            near(height(&face(&crossed, &style), x), want);
        }
        // 分割の片: ランプの後ろ半分だけを持つので、端で半分の高さから始まる。
        let piece = EventFade { fade_in_beats: 2.0, fade_in_lead_beats: 1.0, ..fade(0.0, 0.0) };
        near(height(&face(&piece, &style), 0.0), 0.5);
        assert!(face(&fade(0.0, 0.0), &style).line(FadeEdge::In, (0.0, 160.0)).is_empty(), "fade が無ければ線も無い");
    }

    /// クリップの一部だけの event は、その event の幅に描く。どれだけ拡大しても、画面の外は刻まない。
    #[test]
    fn the_line_stays_on_its_event_and_on_the_screen() {
        let style = style();
        let f = EventFade { start_in_clip_beats: 1.0, len_beats: 2.0, ..fade(1.0, 0.0) };
        let line = face(&f, &style).line(FadeEdge::In, (0.0, 160.0));
        assert_eq!((line[0].0, line.last().unwrap().0), (40.0, 80.0));

        let zoomed = ContentMap { origin_x: -3e7, px_per_beat: 1e7 };
        let long = fade(4.0, 0.0);
        let clip = Rect { x: -100.0, y: 0.0, w: 1000.0, h: 120.0 };
        let line = Face::new(clip, zoomed, &long, &style).line(FadeEdge::In, (0.0, 800.0));
        assert!(line.len() < 2000, "{} 点", line.len());
        assert!((line[0].0 - 0.0).abs() < 1.0 && (line.last().unwrap().0 - 800.0).abs() < 1.0);
    }

    /// 曲の頭の、長さ `len_beats` のクリップ (1 拍 = 40 px、行の高さ 32 px の画面) で、`pos` の正方形を掴む。
    fn grab(len_beats: f64, fades: &[EventFade], pos: (f32, f32)) -> Option<FadeDrag> {
        let fades = (0..).zip(fades).map(|(event_index, fade)| ClipEventFade { event_index, fade: *fade }).collect();
        let tracks = [track(10, "t", vec![ClipView { fades, ..clip(1, 0.0, len_beats, "c") }])];
        let (view, lanes, style) = (test_view(), test_lanes(), style());
        let tops = visible_track_row_tops(&tracks, lanes.y, view.track_top, view.track_row_h);
        FadeDrag::grab(LaneLayout { tracks: &tracks, tops: &tops, view, header_pane: lanes, lanes, style: &style }, pos)
    }

    /// 正方形は名前の帯の下で、fade の終わりに付いて動く。それ以外の所は掴めない。
    #[test]
    fn the_squares_sit_where_the_ramps_end() {
        let at = |f: EventFade, x: f32, y: f32| grab(4.0, &[f], (x, y)).map(|d| d.edge);
        let (head, tail) = (Some(FadeEdge::In), Some(FadeEdge::Out));
        assert_eq!(at(fade(0.0, 0.0), 6.0, 20.0), head, "fade が無ければ左上の角");
        assert_eq!(at(fade(0.0, 0.0), 155.0, 20.0), tail, "右上の角");
        assert_eq!(at(fade(0.0, 0.0), 6.0, 6.0), None, "名前の帯");
        assert_eq!(at(fade(0.0, 0.0), 80.0, 20.0), None, "クリップの真ん中");
        assert_eq!(at(fade(2.0, 0.0), 84.0, 20.0), head, "2 拍の終わり");
        assert_eq!(at(fade(2.0, 0.0), 6.0, 20.0), None, "角には残らない");
        assert_eq!(at(fade(4.0, 0.0), 152.0, 20.0), head, "2 つが重なったら長いほう");
        assert_eq!(at(fade(0.0, 4.0), 6.0, 20.0), tail, "2 つが重なったら長いほう");
        assert!(grab(4.0, &[], (6.0, 20.0)).is_none(), "fade の口が無いクリップ (MIDI など)");
        let short = EventFade { len_beats: 0.5, ..fade(0.0, 0.0) };
        assert!(grab(0.5, &[short], (6.0, 20.0)).is_none(), "狭いクリップは、移動とリサイズに譲る");
        // クリップの後ろ半分の event の角。
        let half = |start| EventFade { start_in_clip_beats: start, len_beats: 2.0, ..fade(0.0, 0.0) };
        let second = grab(4.0, &[half(0.0), half(2.0)], (86.0, 20.0)).map(|d| (d.event, d.edge));
        assert_eq!(second, Some((1, FadeEdge::In)));
    }

    /// 掴んだ正方形を `moves` の順に引く。
    fn pull(f: EventFade, grip: (f32, f32), moves: &[(f32, f32)]) -> Option<FadeEdit> {
        let mut drag = grab(4.0, &[f], grip).expect("正方形の上");
        for (dx, dy) in moves {
            drag.follow((grip.0 + dx, grip.1 + dy), false);
        }
        drag.edit(1.0 / 40.0)
    }

    /// 横に引くと長さ。内側へ引くと伸び、event の長さで止まる。4 px 未満はクリック。
    #[test]
    fn pulling_sideways_changes_the_length() {
        let (left, right) = ((6.0, 20.0), (155.0, 20.0));
        assert_eq!(pull(fade(0.0, 0.0), left, &[(40.0, 0.0)]), Some(FadeEdit::Beats(1.0)));
        assert_eq!(pull(fade(0.0, 0.0), right, &[(-40.0, 0.0)]), Some(FadeEdit::Beats(1.0)));
        assert_eq!(pull(fade(0.0, 0.0), left, &[(400.0, 0.0)]), Some(FadeEdit::Beats(4.0)));
        assert_eq!(pull(fade(1.0, 0.0), (46.0, 20.0), &[(-400.0, 0.0)]), Some(FadeEdit::Beats(0.0)));
        assert_eq!(pull(fade(0.0, 0.0), left, &[(3.0, 3.0)]), None, "手ぶれ");
        // 向きは最初に動いたほうで決まり、途中で反対へ動いても変わらない。
        let grip = (46.0, 20.0);
        assert_eq!(pull(fade(1.0, 0.0), grip, &[(5.0, 0.0), (20.0, 90.0)]), Some(FadeEdit::Beats(1.5)));
        assert!(matches!(pull(fade(1.0, 0.0), grip, &[(0.0, 5.0), (90.0, 20.0)]), Some(FadeEdit::Curve(_))));
        // fade が無ければ曲げる線も無いので、斜めに引き始めても長さ。
        assert_eq!(pull(fade(0.0, 0.0), left, &[(4.0, 6.0), (40.0, 6.0)]), Some(FadeEdit::Beats(1.0)));
    }

    /// 縦に引くと曲がる。上と下で同じだけ、直線をはさんで反対へ。どちらの端でも、上が大きい音。
    #[test]
    fn pulling_up_and_down_bends_equally() {
        let ends = [(fade(2.0, 0.0), (86.0, 20.0)), (fade(0.0, 2.0), (76.0, 20.0))];
        for (f, grip) in ends {
            let middle = |dy: f32| match pull(f, grip, &[(0.0, dy)]) {
                Some(FadeEdit::Curve(curve)) => fade_curve_at(0.5, curve),
                other => panic!("{other:?}"),
            };
            for dy in [5.0, 20.0, 39.0] {
                near(middle(-dy), 0.5 + dy / 80.0);
                near(middle(dy), 0.5 - dy / 80.0);
            }
            assert!(middle(-200.0) > 0.99 && middle(200.0) < 0.01, "端まで届く");
            assert_eq!(pull(f, grip, &[(0.0, 9.0), (0.0, 0.0)]), None, "戻せば元のまま");
        }
        // いまの曲がりの続きから曲がる。
        let curved = fade(2.0, 0.0).with_curve(FadeEdge::In, FadeCurve::Exponential);
        let Some(FadeEdit::Curve(curve)) = pull(curved, (86.0, 20.0), &[(0.0, -8.0)]) else { panic!() };
        near(fade_curve_at(0.5, curve), 0.25 + 0.1);
    }

    /// 前景と裏打ちは逆の極性。下地 (クリップの色 / 波形) がどちらでも縁が立つ。
    #[test]
    fn fade_colors_are_opposite_polarity_and_follow_clip_fill() {
        let lum = |c: Color| daw_ui_core::color::relative_luminance(c.r, c.g, c.b);
        for &(id, _) in crate::theme::BUILTIN_THEMES {
            let theme = crate::theme::Theme::builtin(id).unwrap();
            let style = ArrangementStyle::from_theme(&theme);
            let colors = |fill| fade_colors_for(&theme.core, &style, fill, style.bg);
            let (ink, backing) = colors(Color::rgb(0.10, 0.12, 0.18));
            assert!(lum(ink) > lum(backing), "theme={id}: 暗いクリップには明るい線");
            let (ink, backing) = colors(Color::rgb(0.95, 0.80, 0.35));
            assert!(lum(ink) < lum(backing), "theme={id}: 明るいクリップには暗い線");
        }
    }
}
