//! `SnapConfig` / `SnapMode` の単位 test。
//!
//! Default は `Adaptive ON`。 純データ型なので common に置き、 GUI ライブラリ
//! (daw-ui) には音楽ドメインを持ち込まない (arch 不変条件 #8)。

use common::snap::{SnapConfig, SnapMode};

#[test]
fn default_is_adaptive_on() {
    let cfg = SnapConfig::default();
    assert!(cfg.enabled);
    assert!(matches!(cfg.mode, SnapMode::Adaptive));
    assert!((cfg.min_beat_unit - 1.0 / 128.0).abs() < f64::EPSILON);
    assert_eq!(cfg, SnapConfig::DEFAULT);
}

#[test]
fn off_const_is_inactive() {
    let cfg = SnapConfig::OFF;
    assert!(!cfg.enabled);
    assert!(matches!(cfg.mode, SnapMode::Off));
    assert!(!cfg.is_active(false));
    assert!(!cfg.is_active(true));
    assert!((cfg.snap_beat(1.234, false, 64.0) - 1.234).abs() < 1e-12);
}

#[test]
fn snap_disabled_returns_raw() {
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 16 },
        enabled: false,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    assert!(!cfg.is_active(false));
    assert!((cfg.snap_beat(1.234, false, 64.0) - 1.234).abs() < 1e-12);
    assert!((cfg.snap_delta_at_pivot(0.0, 1.234, false, 64.0) - 1.234).abs() < 1e-12);
}

#[test]
fn alt_pressed_returns_raw() {
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 16 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    assert!(cfg.is_active(false));
    assert!(!cfg.is_active(true));
    assert!((cfg.snap_beat(1.234, true, 64.0) - 1.234).abs() < 1e-12);
    assert!((cfg.snap_delta_at_pivot(0.0, 1.234, true, 64.0) - 1.234).abs() < 1e-12);
}

#[test]
fn straight_16_snaps_to_grid() {
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 16 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    // DAW 業界標準: 1/16 = 16 分音符 = 0.25 拍。 1.234 / 0.25 = 4.936 → round 5 → 5 * 0.25 = 1.25
    let snapped = cfg.snap_beat(1.234, false, 64.0);
    assert!((snapped - 1.25).abs() < 1e-9, "got {snapped}");
}

#[test]
fn triplet_4_unit() {
    let cfg = SnapConfig {
        mode: SnapMode::Triplet { div: 4 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    // DAW 業界標準: 1/4T = 4 分音符 3 連符 = 1 beat の 2/3 = 0.6667 拍。 (8/3)/4 = 0.6667。
    assert!((unit - (8.0 / 3.0 / 4.0)).abs() < 1e-9);
}

#[test]
fn dotted_8_unit() {
    let cfg = SnapConfig {
        mode: SnapMode::Dotted { div: 8 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    // DAW 業界標準: 1/8. = 8 分音符付点 = 0.5 拍 * 1.5 = 0.75 拍。 6/8 = 0.75。
    assert!((unit - 0.75).abs() < 1e-9);
}

#[test]
fn adaptive_picks_coarser_at_low_zoom() {
    let cfg = SnapConfig::DEFAULT;
    // zoom_x = 4 px/beat (zoom out): 1 拍 = 4px、 2 拍 = 8px はどちらも 12px 未満 → 1 bar (4 拍 = 16px)。
    // 旧実装は 1 拍で止まり、小節線しか見えないのに 1 拍に吸着していた。
    let unit = cfg.beat_unit(4.0).unwrap();
    assert!((unit - 4.0).abs() < 1e-12, "got {unit}");

    // zoom_x = 64: 64 * 1/8 = 8 < 12, 64 * 1/4 = 16 >= 12 → unit = 1/4
    let unit = cfg.beat_unit(64.0).unwrap();
    assert!((unit - 0.25).abs() < 1e-9);

    // zoom_x = 1600: 1600 * 1/128 = 12.5 >= 12 → unit = 1/128
    let unit = cfg.beat_unit(1600.0).unwrap();
    assert!((unit - (1.0 / 128.0)).abs() < 1e-9);
}

#[test]
fn adaptive_goes_coarser_than_a_beat_when_zoomed_out() {
    use common::snap::adaptive_unit_beats;
    // 4/4: 1 拍 → 2 拍 (半小節) → 1 bar → 2 bar → 4 bar。常に「12px 以上になる最も細かい段」。
    assert_eq!(adaptive_unit_beats(12.0, 4.0), 1.0);
    assert_eq!(adaptive_unit_beats(6.0, 4.0), 2.0);
    assert_eq!(adaptive_unit_beats(3.0, 4.0), 4.0);
    assert_eq!(adaptive_unit_beats(1.5, 4.0), 8.0);
    assert_eq!(adaptive_unit_beats(0.75, 4.0), 16.0);
    // 3/4: 半小節 (1.5 拍) は整数拍でないので段に無い → 1 拍の次は 1 bar (3 拍)。
    assert_eq!(adaptive_unit_beats(6.0, 3.0), 3.0);
    assert_eq!(adaptive_unit_beats(4.0, 3.0), 3.0);
    assert_eq!(adaptive_unit_beats(3.0, 3.0), 6.0);
    // 6/4 (6 拍): 3 拍 (半小節) の段がある。
    assert_eq!(adaptive_unit_beats(4.0, 6.0), 3.0);
    // 極端な zoom out でも有限の最粗段で止まる。
    assert!(adaptive_unit_beats(1e-6, 4.0).is_finite());
}

#[test]
fn adaptive_unit_spacing_is_at_least_min_px_and_monotonic() {
    use common::snap::adaptive_unit_beats;
    // どの zoom でも線間隔 >= 12px、 かつ zoom を上げると単位は単調に細かくなる (段が入れ替わらない)。
    let mut prev = f64::INFINITY;
    let mut zoom = 0.05_f32;
    while zoom < 5000.0 {
        let u = adaptive_unit_beats(zoom, 4.0);
        let px = f64::from(zoom) * u;
        assert!(px >= 12.0 - 1e-9, "zoom {zoom}: unit {u} → {px}px");
        assert!(u <= prev, "zoom {zoom}: {u} > {prev}");
        prev = u;
        zoom *= 1.1;
    }
}

#[test]
fn min_beat_unit_floor() {
    // min_beat_unit = 1/64 だと Adaptive zoom 1600.0 でも 1/128 まで行かず 1/64 で止まる
    let cfg = SnapConfig {
        mode: SnapMode::Adaptive,
        enabled: true,
        min_beat_unit: 1.0 / 64.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(1600.0).unwrap();
    assert!((unit - (1.0 / 64.0)).abs() < 1e-9, "got {unit}");
}

#[test]
fn snap_delta_at_pivot_lands_pivot_on_grid() {
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 16 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    // 1/16 = 0.25 拍。 pivot 0: -1.234 / 0.25 = -4.936 → round -5 → -5 * 0.25 = -1.25
    let snapped = cfg.snap_delta_at_pivot(0.0, -1.234, false, 64.0);
    assert!((snapped + 1.25).abs() < 1e-9, "got {snapped}");
    // grid から外れた pivot (1.1) を 0.5 動かす → 1.6 が 1.5 に吸着 → 差分 0.4 (delta 自体の丸めなら 0.5)。
    let off_grid = cfg.snap_delta_at_pivot(1.1, 0.5, false, 64.0);
    assert!((off_grid - 0.4).abs() < 1e-9, "got {off_grid}");
}

/// 吸着が効いている間、手ぶれほどの動きでは grid から外れた pivot を寄せない。吸着が無ければ、そのまま効く。
#[test]
fn snap_delta_at_pivot_ignores_a_shaky_click() {
    const PX: f64 = 1.0 / 64.0;
    let on = SnapConfig { mode: SnapMode::Straight { div: 16 }, enabled: true, min_beat_unit: 1.0 / 128.0, time_sig: (4, 4) };
    let delta = |cfg: SnapConfig, px: f64, alt: bool| cfg.snap_delta_at_pivot(1.1, px * PX, alt, 64.0);
    for px in [-3.0, 0.0, 3.0] {
        assert_eq!(delta(on, px, false), 0.0, "{px} px");
        assert!((delta(on, px, true) - px * PX).abs() < 1e-12, "Alt: {px} px");
        let off = SnapConfig { enabled: false, ..on };
        assert!((delta(off, px, false) - px * PX).abs() < 1e-12, "吸着なし: {px} px");
    }
    assert!((delta(on, 5.0, false) - 0.15).abs() < 1e-9, "1.25 に乗る");
}

#[test]
fn snap_beat_zero_returns_zero() {
    let cfg = SnapConfig::DEFAULT;
    assert!(cfg.snap_beat(0.0, false, 64.0).abs() < 1e-12);
    assert!(cfg.snap_delta_at_pivot(0.0, 0.0, false, 64.0).abs() < 1e-12);
}

#[test]
fn min_visible_grid_px_boundary_64() {
    // 12px 閾値の確認: zoom 48 (= 12 / 0.25) で 1/4 が境界
    // 48 * 1/4 = 12 ちょうど → unit = 1/4 が選ばれる
    // 48 * 1/8 = 6 < 12 → 1/8 は行き過ぎ
    let cfg = SnapConfig::DEFAULT;
    let unit = cfg.beat_unit(48.0).unwrap();
    assert!((unit - 0.25).abs() < 1e-9, "got {unit}");
}

// (M14 Phase 61c / daw_01 #011) Bars { count } 系 unit test。 1 bar = `time_sig.0 * 4 /
// time_sig.1` 拍 (4/4 → 4 拍、 3/4 → 3 拍、 6/8 → 3 拍)。 count = 0 は None で defensive。

#[test]
fn bars_1_at_4_4_is_4_beats() {
    let cfg = SnapConfig {
        mode: SnapMode::Bars { count: 1 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    assert!((unit - 4.0).abs() < 1e-9, "1 bar @ 4/4 = 4 拍、 got {unit}");
}

#[test]
fn bars_2_at_3_4_is_6_beats() {
    let cfg = SnapConfig {
        mode: SnapMode::Bars { count: 2 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (3, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    // 3/4: beats_per_bar = 3 * 4 / 4 = 3 拍。 2 bars = 6 拍。
    assert!((unit - 6.0).abs() < 1e-9, "2 bars @ 3/4 = 6 拍、 got {unit}");
}

#[test]
fn bars_4_at_6_8_is_12_beats() {
    let cfg = SnapConfig {
        mode: SnapMode::Bars { count: 4 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (6, 8),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    // 6/8: beats_per_bar = 6 * 4 / 8 = 3 拍。 4 bars = 12 拍。
    assert!((unit - 12.0).abs() < 1e-9, "4 bars @ 6/8 = 12 拍、 got {unit}");
}

#[test]
fn bars_count_zero_returns_none() {
    let cfg = SnapConfig {
        mode: SnapMode::Bars { count: 0 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    assert!(
        cfg.beat_unit(64.0).is_none(),
        "Bars count=0 は None (defensive、 dropdown 等で 0 漏れ防止)"
    );
}

#[test]
fn bars_snap_aligns_to_bar_boundary() {
    // 4/4 で raw 7.3 拍 → 1 bar (= 4 拍) snap → round(7.3 / 4) = round(1.825) = 2 → 2 * 4 = 8.0
    let cfg = SnapConfig {
        mode: SnapMode::Bars { count: 1 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let snapped = cfg.snap_beat(7.3, false, 64.0);
    assert!((snapped - 8.0).abs() < 1e-9, "Bars 1 で 7.3 → 8.0 (2 小節目頭)、 got {snapped}");
}

// (M14 Phase 63a / daw_01 #015) DAW 業界標準対応の明示テスト。
// label "1/N" は N 分音符 (Nth note)、 quarter note (1/4) を 1 beat の基準とする
// (Cubase / Live / Reaper / FL Studio で共通)。

#[test]
fn straight_4_is_one_beat() {
    // 1/4 note = quarter note = 1 beat (DAW 業界標準の基準)
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 4 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    assert!((unit - 1.0).abs() < 1e-9, "1/4 note = 1 beat、 got {unit}");
}

#[test]
fn straight_8_is_half_beat() {
    // 1/8 note = eighth note = 0.5 beat
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 8 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    assert!((unit - 0.5).abs() < 1e-9, "1/8 note = 0.5 beat、 got {unit}");
}

#[test]
fn straight_1_is_whole_note() {
    // 1/1 note = whole note = 4 beats (= 4/4 では 1 bar、 3/4 / 6/8 では 1 bar と異なる)
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 1 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    assert!((unit - 4.0).abs() < 1e-9, "1/1 note = 4 beats (whole note)、 got {unit}");
}

#[test]
fn straight_16_is_quarter_beat() {
    // 1/16 note = sixteenth note = 0.25 beat
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 16 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    assert!((unit - 0.25).abs() < 1e-9, "1/16 note = 0.25 beat、 got {unit}");
}

#[test]
fn triplet_4_is_two_thirds_beat() {
    // 1/4T = 4 分音符 3 連符 = 1 beat の 2/3 = 0.6667 beat
    let cfg = SnapConfig {
        mode: SnapMode::Triplet { div: 4 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    assert!((unit - 2.0 / 3.0).abs() < 1e-9, "1/4T = 2/3 beat、 got {unit}");
}

#[test]
fn dotted_4_is_one_and_half_beat() {
    // 1/4. = 4 分音符付点 = 1 beat * 1.5 = 1.5 beat
    let cfg = SnapConfig {
        mode: SnapMode::Dotted { div: 4 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let unit = cfg.beat_unit(64.0).expect("active");
    assert!((unit - 1.5).abs() < 1e-9, "1/4. = 1.5 beat、 got {unit}");
}

#[test]
fn straight_div_1_vs_bars_count_1_at_3_4_diverges() {
    // 4/4 では Straight { div: 1 } (= 4 beats) と Bars { count: 1 } (= 4 beats) は同値、
    // 3/4 では Straight = 4 beats、 Bars = 3 beats で分岐 (両概念併存の意義)。
    let straight = SnapConfig {
        mode: SnapMode::Straight { div: 1 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (3, 4),
    };
    let bars = SnapConfig {
        mode: SnapMode::Bars { count: 1 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (3, 4),
    };
    let s_unit = straight.beat_unit(64.0).expect("active");
    let b_unit = bars.beat_unit(64.0).expect("active");
    assert!(
        (s_unit - 4.0).abs() < 1e-9,
        "Straight div=1 は time_sig 非依存で 4 beats、 got {s_unit}"
    );
    assert!(
        (b_unit - 3.0).abs() < 1e-9,
        "Bars count=1 @ 3/4 = 3 beats、 got {b_unit}"
    );
    assert!(
        (s_unit - b_unit).abs() > 0.5,
        "3/4 では Straight div=1 と Bars count=1 は分岐する (両概念併存)"
    );
}

#[test]
fn straight_div_1_vs_bars_count_1_at_4_4_match() {
    // 4/4 では Straight { div: 1 } と Bars { count: 1 } が同値 (両者 4 beats)。
    let straight = SnapConfig {
        mode: SnapMode::Straight { div: 1 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let bars = SnapConfig {
        mode: SnapMode::Bars { count: 1 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    let s_unit = straight.beat_unit(64.0).expect("active");
    let b_unit = bars.beat_unit(64.0).expect("active");
    assert!((s_unit - b_unit).abs() < 1e-9, "4/4 では一致、 got s={s_unit} b={b_unit}");
}

/// クリックした場所に物を置くときは、マスのどこを押してもそのマスの左の線から始まる。
#[test]
fn cell_start_never_jumps_to_the_next_cell() {
    let cfg = SnapConfig {
        mode: SnapMode::Straight { div: 16 },
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };
    // 線の真上 (換算誤差で僅かに手前に出た値も) / マスの左寄り / 右端の手前 → どれも 1.0
    for raw in [1.0, 1.0 - 1e-6, 1.05, 1.24] {
        let got = cfg.snap_beat_to_cell_start(raw, false, 64.0);
        assert!((got - 1.0).abs() < 1e-9, "raw {raw} → {got}");
    }
    // Alt は吸着なし
    assert!((cfg.snap_beat_to_cell_start(1.24, true, 64.0) - 1.24).abs() < 1e-12);
}

/// 左端を外へ伸ばしたクリップ (窓が負の拍から始まる) のノートも、0 へ寄らずに近い線へ寄る。
#[test]
fn quantize_in_window_reaches_lines_before_content_zero() {
    use common::snap::quantize_content_beat_in_window as quantize;
    for (beat, want) in [(-0.6, -0.5), (-1.9, -2.0), (0.1, 0.0), (3.9, 3.5)] {
        assert_eq!(quantize(beat, 8.0, 0.5, (-2.0, 4.0)), want, "{beat}");
    }
}

/// 引いた範囲の左端はマスの左の線、右端は最寄りの線。短くても 1 マスで、動かさなければ幅ゼロ。
#[test]
fn 範囲の左端はマスの左の線に吸着する() {
    let cfg = SnapConfig { mode: SnapMode::Straight { div: 4 }, enabled: true, min_beat_unit: 1.0 / 128.0, time_sig: (4, 4) };
    for (a, b, want) in [
        (1.9, 4.1, (1.0, 4.0)),
        (1.9, 4.6, (1.0, 5.0)),
        (4.6, 1.9, (1.0, 5.0)),
        (2.0, 3.0, (2.0, 3.0)),
        (1.1, 1.3, (1.0, 2.0)),
        (1.9, 1.7, (1.0, 2.0)),
    ] {
        assert_eq!(cfg.snap_range(a, b, true, false, 64.0), want, "{a} から {b}");
    }
    let (start, end) = cfg.snap_range(1.9, 1.91, false, false, 64.0);
    assert!((end - start).abs() < 1e-12, "クリックは幅ゼロ");
    assert_eq!(cfg.snap_range(4.6, 1.9, true, true, 64.0), (1.9, 4.6), "Alt");
}
