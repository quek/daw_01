//! r.md #73: オートメーションの線 (`curve.rs`) と、レーンの中の当たり判定 (`lane_layout.rs`) の単体テスト。
//!
//! 線について assert するのは「見えるもの」= 画面上の位置だけ (保存する `bend` の符号は区間の向きで逆になる)。

use super::curve::{Bend, LinePlot};
use super::*;
use common::model::{AutomationContent, AutomationCurve, AutomationPoint, ParamRange};

// ============================================================
// 足場
// ============================================================

/// 音量の目盛 (下端は無音)。
const VOLUME: ParamRange = ParamRange::Fader;
/// 対数の目盛。
const LOG: ParamRange = ParamRange::Log { lo: 0.1, hi: 10.0 };
/// 等間隔の目盛。
const UNIT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 1.0 };

const CLIP: AutomationClipKey = AutomationClipKey { track: 10, lane: 1, clip: 1 };

/// 拍 0..1 が x 0..100、目盛の上端が y 0、下端が y 100 の面。
fn plot(range: ParamRange) -> LinePlot {
    LinePlot { range, x0: 0.0, px_per_beat: 100.0, top: 0.0, h: 100.0 }
}

fn point(id: u32, time_beat: f64, value: f64, curve: AutomationCurve) -> AutomationPoint {
    AutomationPoint { id, time_beat, value, curve }
}

/// 拍 0 の `a` から拍 1 の `b` までの 1 区間。
fn segment(a: f64, b: f64, curve: AutomationCurve) -> Vec<AutomationPoint> {
    vec![point(1, 0.0, a, AutomationCurve::Linear), point(2, 1.0, b, curve)]
}

/// 区間の途中 `u` の、線の y。
fn y_at(range: ParamRange, (a, b): (f64, f64), curve: AutomationCurve, u: f64) -> f32 {
    plot(range).y(range.between(a, b, curve.shape(u)))
}

fn style() -> ArrangementStyle {
    ArrangementStyle::from_theme(&crate::theme::Theme::builtin("dark").expect("組込みダークテーマは常に存在する"))
}

fn distance(a: (f32, f32), b: (f32, f32), p: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = (dx * dx + dy * dy).max(1e-12);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    (p.0 - a.0 - dx * t).hypot(p.1 - a.1 - dy * t)
}

// ============================================================
// 描く線
// ============================================================

const EVERY_CURVE: [AutomationCurve; 8] = [
    AutomationCurve::Hold,
    AutomationCurve::Linear,
    AutomationCurve::Arc { bend: 0.0 },
    AutomationCurve::Arc { bend: 3.0 },
    AutomationCurve::Arc { bend: -100.0 },
    AutomationCurve::SCurve { bend: 0.0 },
    AutomationCurve::SCurve { bend: 8.0 },
    AutomationCurve::SCurve { bend: -2.0 },
];

/// どの形の区間でも、描く線は再生で読む値を通る。対数の目盛でも、目盛の外へ出る値でも。
#[test]
fn drawn_line_is_the_line_that_plays() {
    let cases =
        [(VOLUME, 0.0, 1.6), (VOLUME, 1.6, 0.01), (LOG, 0.2, 8.0), (LOG, 8.0, 0.2), (UNIT, -0.5, 0.5), (UNIT, 3.0, -2.0)];
    for (range, a, b) in cases {
        for curve in EVERY_CURVE {
            let content = AutomationContent { points: segment(a, b, curve), next_point_id: 3 };
            // 最初の点の手前と、最後の点の後ろも。
            let line = plot(range).line(&content.points, (-0.5, 1.5));
            assert_eq!(line.first(), Some(&(-50.0, plot(range).y(a))), "{curve:?} {a}→{b}: 左端");
            assert_eq!(line.last(), Some(&(150.0, plot(range).y(b))), "{curve:?} {a}→{b}: 右端");
            for i in -500..1500 {
                let beat = f64::from(i) / 1000.0;
                let plays = plot(range).y(common::automation::evaluate_clip(&content, range, beat));
                let gaps = line.windows(2).map(|w| distance(w[0], w[1], (plot(range).x(beat), plays)));
                let gap = gaps.fold(f32::MAX, f32::min);
                assert!(gap < 0.4, "{range:?} {curve:?} {a}→{b}: 拍 {beat} で線が {gap}px 離れている");
            }
        }
    }
}

/// 直線の区間は、対数の目盛の対象でも画面で 1 本の直線。目盛の外へ出る区間は端に張り付いてから折れる。
#[test]
fn a_straight_segment_is_straight_on_screen() {
    let line = |range, a, b| plot(range).line(&segment(a, b, AutomationCurve::Linear), (0.0, 1.0));
    assert_eq!(line(LOG, 0.5, 5.0).len(), 2);
    assert_eq!(line(VOLUME, 0.4, 1.6).len(), 2);

    let off_screen = line(UNIT, -0.5, 0.5);
    let gap = |p: (f32, f32)| off_screen.windows(2).map(|w| distance(w[0], w[1], p)).fold(f32::MAX, f32::min);
    assert!(gap((45.0, 100.0)) < 0.5, "前半は下端: {off_screen:?}");
    assert!(gap((75.0, 75.0)) < 0.5, "後半は実際の値: {off_screen:?}");
}

// ============================================================
// 線を掴んで曲げる
// ============================================================

/// `y` を押して、`to` を順に通ったところ。
fn drag_line(range: ParamRange, ends: (f64, f64), from: AutomationCurve, u: f64, y: f32, to: &[f32]) -> Bend {
    let mut bend = Bend::grab(plot(range), ends, from, u, y);
    for y in to {
        bend.follow(*y, false);
    }
    bend
}

/// 掴んだ所の線は、上りでも下りでも、どの形から始めても、指と同じだけ上下する。区間の上下の端まで届く。
#[test]
fn the_grabbed_spot_follows_the_finger() {
    let starts = [
        AutomationCurve::Linear,
        AutomationCurve::Arc { bend: 2.0 },
        AutomationCurve::Arc { bend: -2.0 },
        AutomationCurve::SCurve { bend: 3.0 },
    ];
    for (range, low, high) in [(VOLUME, VOLUME.from_norm(0.2), VOLUME.from_norm(0.8)), (LOG, 0.2, 8.0)] {
        let (top, bottom) = (plot(range).y(high), plot(range).y(low));
        for ends in [(low, high), (high, low)] {
            for from in starts {
                for u in [0.1, 0.35, 0.7, 0.9] {
                    let press = y_at(range, ends, from, u);
                    // S 字の片側は、区間の真ん中の高さまでしか動かない。
                    let (reach_top, reach_bottom) = match (from, (u < 0.5) == (ends.0 < ends.1)) {
                        (AutomationCurve::SCurve { .. }, true) => ((top + bottom) * 0.5, bottom),
                        (AutomationCurve::SCurve { .. }, false) => (top, (top + bottom) * 0.5),
                        _ => (top, bottom),
                    };
                    for wanted in [reach_top + 2.0, press - 3.0, press + 3.0, reach_bottom - 2.0] {
                        if wanted <= reach_top || wanted >= reach_bottom {
                            continue;
                        }
                        // 手ぶれの幅を越えて引いてから、目的の所へ。
                        let bend = drag_line(range, ends, from, u, press, &[press + 20.0, wanted]);
                        let got = y_at(range, ends, bend.curve, u);
                        assert!(
                            (got - wanted).abs() < 0.1,
                            "{from:?} {ends:?} の {u}: {press} から {wanted} へ引くと {got} ({:?})",
                            bend.curve
                        );
                    }
                }
            }
        }
    }
}

/// 上へ引いた量と下へ引いた量が同じなら、線は直線をはさんで同じだけ曲がる。
#[test]
fn bending_up_and_down_is_symmetric() {
    let (low, high) = (VOLUME.from_norm(0.2), VOLUME.from_norm(0.8));
    for ends in [(low, high), (high, low)] {
        let bent = |to: f32| {
            let bend = drag_line(VOLUME, ends, AutomationCurve::Linear, 0.5, 50.0, &[to]);
            move |u: f64| y_at(VOLUME, ends, bend.curve, u)
        };
        let (up, down) = (bent(30.0), bent(70.0));
        for i in 0..=10 {
            let u = f64::from(i) / 10.0;
            assert!((up(u) + down(1.0 - u) - 100.0).abs() < 0.01, "{ends:?} の {u}");
        }
    }
}

/// 押しただけ / 押した所へ戻したときは元の形のまま。階段は、動かし始めても線が跳ばない。
#[test]
fn grabbing_does_not_change_the_line() {
    let ends = (VOLUME.from_norm(0.2), VOLUME.from_norm(0.8));
    for from in EVERY_CURVE {
        assert_eq!(drag_line(VOLUME, ends, from, 0.3, 70.0, &[]).changed(), None, "{from:?}: 押しただけ");
        let back = drag_line(VOLUME, ends, from, 0.3, 70.0, &[60.0, 70.0]);
        assert_eq!(back.changed(), None, "{from:?}: 元の所へ戻した");
    }
    // 数 px の手ぶれでは曲がらない。動かし始めた後は、押した所の近くでも付いてくる。
    let from_hold = |to: &[f32]| drag_line(VOLUME, ends, AutomationCurve::Hold, 0.3, 80.0, to);
    assert_eq!(from_hold(&[78.0]).changed(), None);
    let bend = from_hold(&[70.0, 79.0]);
    for u in [0.1, 0.3, 0.6] {
        let y = y_at(VOLUME, ends, bend.curve, u);
        assert!((y - 80.0).abs() < 10.0, "階段を 1px 動かした線が {u} で {y} に居る");
    }
}

/// 切り立った所も、階段の縦の線も、線の近くなら掴める。水平な区間とオン / オフの対象は掴めない。
#[test]
fn any_visible_part_of_the_line_can_be_grabbed() {
    let hit = |range, a, b, curve, pos| {
        let grabbed = plot(range).segment_at(CLIP, &segment(a, b, curve), (0.0, 1.0), pos, &style());
        grabbed.map(|s| s.point)
    };
    let end = Some(AutomationPointKey { clip: CLIP, point: 2 });
    // 縦に切り立った弧の、右端近くの中ほどの高さ (真下 / 真上の線までは掴める距離より遠い)。
    assert_eq!(hit(VOLUME, 0.0, 2.0, AutomationCurve::Arc { bend: 60.0 }, (95.0, 50.0)), end);
    assert_eq!(hit(VOLUME, 0.0, 2.0, AutomationCurve::Hold, (97.0, 50.0)), end);
    assert_eq!(hit(VOLUME, 0.0, 2.0, AutomationCurve::Hold, (50.0, 50.0)), None, "階段の途中の何も無い所");
    assert_eq!(hit(VOLUME, 1.0, 1.0, AutomationCurve::Linear, (50.0, 50.0)), None, "水平");
    assert_eq!(hit(ParamRange::Toggle, 0.0, 1.0, AutomationCurve::Hold, (50.0, 100.0)), None, "オン / オフ");
}

// ============================================================
// レーンの中の当たり判定
// ============================================================

const LANES: Rect = Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 };

/// 高さ 20px のトラック行の下に、高さ 100px のレーンが 1 本。1 拍 = 50px (曲の頭から 4 拍)。
fn lane_with(range: ParamRange, clips: Vec<ArrangementAutomationClip>) -> [ArrangementTrack; 1] {
    let lane = ArrangementAutomationLane {
        id: 1,
        range,
        label: Arc::from("test"),
        color: Color::rgb(1.0, 1.0, 1.0),
        enabled: true,
        visible: true,
        height_px: 100,
        default_value: 0.5,
        clips,
    };
    [ArrangementTrack {
        id: 10,
        name: Arc::from("t"),
        muted: false,
        solo: false,
        armed: false,
        disabled: false,
        clips: Vec::new(),
        volume: 1.0,
        peak: (0.0, 0.0),
        parent_id: None,
        depth: 0,
        automation_lanes_collapsed: false,
        automation_lanes: vec![lane],
        collapsed: false,
        row_h: None,
        kind: TrackKind::Audio,
        color: None,
        marks: Default::default(),
    }]
}

fn clip(id: u32, start_beat: f64, len_beats: f64, points: Vec<AutomationPoint>) -> ArrangementAutomationClip {
    ArrangementAutomationClip {
        id,
        start_beat,
        len_beats,
        name: Arc::from("c"),
        color: None,
        points,
        share_group_color: None,
        in_active_group: false,
    }
}

fn layout<'a>(tracks: &'a [ArrangementTrack], style: &'a ArrangementStyle) -> LaneLayout<'a> {
    let view = ArrangementView {
        start_beat: 0.0,
        scroll_beat_raw: 0.0,
        len_beats: 4.0,
        zoom_range: (crate::app_types::ARRANGE_ZOOM_MIN, f32::MAX),
        track_top: 0.0,
        tracks_visible: 8.0,
        track_row_h: 20.0,
        header_w: 0.0,
        ruler_h: 0.0,
        playhead_beat: None,
        home_beat: None,
        loop_range: None,
        data_generation: 0,
        bpm: 120.0,
        time_sig: (4, 4),
        snap: SnapConfig::OFF,
        arranger_lane_h: 0.0,
        automation_follows_clips: false,
    };
    LaneLayout { tracks, tops: &[0.0, 120.0], view, header_pane: Rect { w: 0.0, ..LANES }, lanes: LANES, style }
}

/// レーンのクリップの、高さの真ん中の y。
fn middle(style: &ArrangementStyle) -> f32 {
    let pad = style.automation_clip_v_pad_px;
    20.0 + pad + 0.5 * (100.0 - pad * 2.0)
}

/// 描いた線の上で当たり、離れると当たらない。
#[test]
fn the_line_is_grabbed_where_it_is_drawn() {
    let style = style();
    let ends = [(1, 0.0, 0.2), (2, 4.0, 0.8)];
    let points = ends.map(|(id, beat, height)| point(id, beat, VOLUME.from_norm(height), AutomationCurve::Linear));
    let tracks = lane_with(VOLUME, vec![clip(1, 0.0, 4.0, points.to_vec())]);
    let y = middle(&style);
    let hit = |x: f32, y: f32| layout(&tracks, &style).segment_at((x, y)).map(|s| s.point);
    assert_eq!(hit(100.0, y), Some(AutomationPointKey { clip: CLIP, point: 2 }), "区間は後ろの点が持つ");
    assert_eq!(hit(100.0, y - 20.0), None, "20px 離れたら当たらない");
}

/// 点の当たり円 (半径 = 点の半径 × 2) が重なると、**近い点**に当たる (走査の最後に当たった点ではない)。
/// 同じ距離なら後に描いた点 — 選択中の点は非選択の上に描き直すので選択中、同じ選択状態なら後ろの点。
#[test]
fn the_nearest_of_overlapping_points_is_hit() {
    let style = style();
    // 点 1 は x=100、点 2 は x=112.5。
    let points = [(1, 2.0), (2, 2.25)].map(|(id, beat)| point(id, beat, 0.5, AutomationCurve::Linear));
    let tracks = lane_with(UNIT, vec![clip(1, 0.0, 4.0, points.to_vec())]);
    assert!(style.automation_point_radius_px.max(2.0) * 2.0 >= 6.25, "当たり円が 2 点の中間まで届く前提");
    let key = |point: u32| AutomationPointKey { clip: CLIP, point };
    let hit = |x: f32, selected: &[AutomationPointKey]| {
        layout(&tracks, &style).point_at((x, middle(&style)), selected).map(|k| k.point)
    };
    assert_eq!(hit(105.0, &[]), Some(1), "点 1 に 5px / 点 2 に 7.5px");
    assert_eq!(hit(107.0, &[]), Some(2), "点 1 に 7px / 点 2 に 5.5px");
    assert_eq!(hit(106.25, &[]), Some(2), "同じ距離は後ろの点");
    assert_eq!(hit(106.25, &[key(1)]), Some(1), "同じ距離は上に描き直す選択中の点");
}

/// クリップの端の内外はリサイズ、間は移動。隣のクリップの外側の帯と重なる所では、内側に居るクリップが勝つ。
#[test]
fn clip_edges_do_not_steal_from_the_neighbour() {
    let style = style();
    // x=50..100 と、すぐ隣の x=100..200。
    let tracks = lane_with(UNIT, vec![clip(1, 1.0, 1.0, Vec::new()), clip(2, 2.0, 2.0, Vec::new())]);
    let zone = |x: f32| {
        let hit = layout(&tracks, &style).clip_zone_at((x, middle(&style)), 6.0);
        hit.map(|(_, clip, kind)| (clip.id, kind))
    };
    assert_eq!(zone(40.0), None);
    assert_eq!(zone(47.0), Some((1, ClipDragKind::ResizeLeft)), "外側の帯");
    assert_eq!(zone(75.0), Some((1, ClipDragKind::Move)));
    assert_eq!(zone(98.0), Some((1, ClipDragKind::ResizeRight)));
    assert_eq!(zone(102.0), Some((2, ClipDragKind::ResizeLeft)));
}
