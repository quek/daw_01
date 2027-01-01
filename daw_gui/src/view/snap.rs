//! Grid snap UI ヘルパ。
//!
//! Phase A の暫定実装は M14 Phase 60 で gui_01 (`daw_ui_core::SnapConfig`) に移行した。
//! 本モジュールは gui_01 type の re-export と、daw_01 専用の dropdown UI 用 helper
//! (`SNAP_LABELS` / `choice_to_mode` / `narrow_choice` 等) を持つ。
//!
//! 注意: `SnapConfig::default() == Adaptive ON` (gui_01 #010 で確定)。 daw_01 は
//! `editor_snap_choice` 等から明示的に SnapMode を組み立てるので Default に依存しない。
//!
//! `1/1` (= whole note = 4 beats) は dropdown 候補から除外: 4/4 では `1 bar` と同値、
//! 4/4 以外でも user の運用上不要のため (gui_01 SnapMode::Straight { div: 1 } 自体は残る)。
//! `Adaptive` は `1/2` と `1 bar` の中間 (粗 ↔ 細の連続移動の架け橋) に配置。

pub use common::snap::{SnapConfig, SnapMode};

use daw_ui_core::widgets::toggle_button::ToggleButtonStyle;
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::theme::Palette;

/// Snap dropdown に並ぶ choice 一覧。index は AppData.{pianoroll,arrange}_snap_choice と同期。
pub const SNAP_LABELS: &[&str] = &[
    "1/2", "1/4", "1/8", "1/16", "1/32", "1/64", "1/128", // 0..=6  Straight (1/1 除外)
    "1/2T", "1/4T", "1/8T", "1/16T", "1/32T",             // 7..=11 Triplet
    "1/4.", "1/8.", "1/16.", "1/32.",                     // 12..=15 Dotted
    "Adaptive",                                           // 16
    "1 bar", "2 bar", "4 bar",                            // 17..=19 Bars
];

pub const CHOICE_EDITOR_DEFAULT: u8 = 3; // "1/16"
pub const CHOICE_ARRANGE_DEFAULT: u8 = 1; // "1/4"

/// `editor_snap_choice` / `arrange_snap_choice` index → SnapMode 変換。
/// 不正 index は SnapMode::Off を返す。
pub fn choice_to_mode(idx: u8) -> SnapMode {
    match idx {
        0 => SnapMode::Straight { div: 2 },
        1 => SnapMode::Straight { div: 4 },
        2 => SnapMode::Straight { div: 8 },
        3 => SnapMode::Straight { div: 16 },
        4 => SnapMode::Straight { div: 32 },
        5 => SnapMode::Straight { div: 64 },
        6 => SnapMode::Straight { div: 128 },
        7 => SnapMode::Triplet { div: 2 },
        8 => SnapMode::Triplet { div: 4 },
        9 => SnapMode::Triplet { div: 8 },
        10 => SnapMode::Triplet { div: 16 },
        11 => SnapMode::Triplet { div: 32 },
        12 => SnapMode::Dotted { div: 4 },
        13 => SnapMode::Dotted { div: 8 },
        14 => SnapMode::Dotted { div: 16 },
        15 => SnapMode::Dotted { div: 32 },
        16 => SnapMode::Adaptive,
        17 => SnapMode::Bars { count: 1 },
        18 => SnapMode::Bars { count: 2 },
        19 => SnapMode::Bars { count: 4 },
        _ => SnapMode::Off,
    }
}

/// SnapMode → choice index (該当無しなら None)。
/// `Straight { div: 1 }` (= "1/1") は dropdown から除外したため None を返す。
pub fn mode_to_choice(mode: SnapMode) -> Option<u8> {
    match mode {
        SnapMode::Straight { div: 2 } => Some(0),
        SnapMode::Straight { div: 4 } => Some(1),
        SnapMode::Straight { div: 8 } => Some(2),
        SnapMode::Straight { div: 16 } => Some(3),
        SnapMode::Straight { div: 32 } => Some(4),
        SnapMode::Straight { div: 64 } => Some(5),
        SnapMode::Straight { div: 128 } => Some(6),
        SnapMode::Triplet { div: 2 } => Some(7),
        SnapMode::Triplet { div: 4 } => Some(8),
        SnapMode::Triplet { div: 8 } => Some(9),
        SnapMode::Triplet { div: 16 } => Some(10),
        SnapMode::Triplet { div: 32 } => Some(11),
        SnapMode::Dotted { div: 4 } => Some(12),
        SnapMode::Dotted { div: 8 } => Some(13),
        SnapMode::Dotted { div: 16 } => Some(14),
        SnapMode::Dotted { div: 32 } => Some(15),
        SnapMode::Adaptive => Some(16),
        SnapMode::Bars { count: 1 } => Some(17),
        SnapMode::Bars { count: 2 } => Some(18),
        SnapMode::Bars { count: 4 } => Some(19),
        _ => None,
    }
}

/// エディタの段 (ピアノロール / Audio Editor / Automation Editor) のスナップ。3 つで 1 つの設定を使う: アレンジでクリップを並べる
/// 細かさと、中身を編集する細かさを別々に選べるように。
pub fn editor_snap_config(app: &AppData) -> SnapConfig {
    SnapConfig {
        mode: choice_to_mode(app.cur.view.editor_snap_choice),
        enabled: app.cur.view.editor_snap_enabled,
        min_beat_unit: 1.0 / 128.0,
        time_sig: app.cur.song_doc.song().time_sig,
    }
}

/// 帯の 18 px の行に収まる小さめのトグル (標準の角丸 6px・14px 文字より 1 段小さい)。
/// 色は毎フレームのパレットから引く (r.md #48: `const` はテーマ切替に追従できない)。
pub(crate) fn toolbar_toggle_style(p: &Palette) -> ToggleButtonStyle {
    ToggleButtonStyle { radius: 3.0, font_size: 12.0, ..ToggleButtonStyle::from_palette(p) }
}

/// エディタの段の上の帯。ピアノロールのボタンの帯と、Audio Editor / Automation Editor の見出しの行で共通
/// (開いているクリップの種類が替わっても、スナップの欄が同じ所に出るように)。
pub(crate) const EDITOR_BAR_H: f32 = 24.0;
pub(crate) const EDITOR_BAR_PAD: f32 = 6.0;
pub(crate) const EDITOR_BAR_BUTTON_H: f32 = 18.0;
/// 帯の左端に並べる、スナップの ON / OFF とグリッド間隔の欄の幅。
pub(crate) const EDITOR_TOGGLE_W: f32 = 60.0;
pub(crate) const EDITOR_UNIT_W: f32 = 90.0;

/// エディタのスナップの ON / OFF。
pub(crate) fn draw_editor_toggle(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    let style = toolbar_toggle_style(&app.theme.core);
    ui.toggle_button_at("editor_snap_toggle", "Snap", rect, app.cur.view.editor_snap_enabled, &style, |new| {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetEditorSnapEnabled(new)))
    });
}

/// エディタのグリッド間隔の選択欄。
pub(crate) fn draw_editor_unit(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    if let Some(idx) = ui.dropdown("editor_snap_unit", rect, SNAP_LABELS, app.cur.view.editor_snap_choice as usize) {
        #[allow(clippy::cast_possible_truncation)]
        let choice = idx as u8;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetEditorSnapChoice(choice))));
    }
}

pub fn arrange_snap_config(app: &AppData) -> SnapConfig {
    SnapConfig {
        mode: choice_to_mode(app.cur.view.arrange_snap_choice),
        enabled: app.cur.view.arrange_snap_enabled,
        min_beat_unit: 1.0 / 128.0,
        time_sig: app.cur.song_doc.song().time_sig,
    }
}

/// ピアノロール 3 段目グリッド (スナップ細分線) の「線間隔 (拍)」を返す。
/// `None` = subdivision なし (snap OFF / 拍以上に粗いスナップ)。
///
/// gui_01 の `bar_beat_grid` には「1 拍あたり分割数」ではなく **線間隔 (interval_beats)**
/// を渡す。これで直線/三連/付点すべてを literal に表現でき、1/4T (= 0.667 拍間隔 = 1 拍に
/// 1.5 本 = 非整数 per-beat) も正しく描ける。`interval_beats < 1.0` (= 拍より細かい) の
/// ときだけ `Some` を返し、3 段目を追加する (= 合意した「拍より細かいときだけ」ルール)。
///
/// - Straight / Triplet / Bars → snap unit (`beat_unit`) をそのまま線間隔に。
///   例: 1/16 → 0.25, 1/8T → 0.333, 1/4T → 0.667, 1/2T → 1.333(→None), 1/4 → 1.0(→None)。
/// - Dotted{div} → 付点間隔 (`6/div`) は不規則格子なので使わず、**内包する直線格子**
///   `2/div` 拍 (1/8. → 0.25 = 1/16 線、1/16. → 0.125 = 1/32 線) を返す。
/// - Adaptive → `None`。3 段目ではなく「線 = 吸着単位」の `GridLines::Unit` で描く
///   (`GridLines::from_snap` が `beat_unit` から組む)。
#[must_use]
pub fn subgrid_interval_beats(cfg: SnapConfig, zoom_x_px_per_beat: f32) -> Option<f64> {
    if !cfg.is_active(false) {
        return None;
    }
    let interval = match cfg.mode {
        SnapMode::Adaptive => return None,
        SnapMode::Dotted { div } => 2.0 / f64::from(div.max(1)),
        _ => cfg.beat_unit(zoom_x_px_per_beat)?,
    };
    (interval < 1.0 - 1e-6).then_some(interval)
}

/// "1" キー (Narrow Grid): 細かく方向。 流れ:
/// `4 bar → 2 bar → 1 bar → Adaptive → 1/2 → 1/4 → ... → 1/128` (no-op)。
/// Triplet / Dotted 系は内部で div 倍化 (32 で頭打ち)。
pub fn narrow_choice(idx: u8) -> u8 {
    let mode = choice_to_mode(idx);
    let new_mode = match mode {
        SnapMode::Bars { count } if count > 1 => SnapMode::Bars { count: count / 2 },
        SnapMode::Bars { count: 1 } => SnapMode::Adaptive,
        SnapMode::Adaptive => SnapMode::Straight { div: 2 },
        SnapMode::Straight { div } if div < 128 => SnapMode::Straight { div: div * 2 },
        SnapMode::Triplet { div } if div < 32 => SnapMode::Triplet { div: div * 2 },
        SnapMode::Dotted { div } if div < 32 => SnapMode::Dotted { div: div * 2 },
        other => other,
    };
    mode_to_choice(new_mode).unwrap_or(idx)
}

/// "2" キー (Widen Grid): 粗く方向。 流れ:
/// `1/128 → ... → 1/4 → 1/2 → Adaptive → 1 bar → 2 bar → 4 bar` (no-op)。
/// Triplet / Dotted 系は内部で div 半分 (Triplet は 2 で / Dotted は 4 で底)。
pub fn widen_choice(idx: u8) -> u8 {
    let mode = choice_to_mode(idx);
    let new_mode = match mode {
        SnapMode::Straight { div } if div > 2 => SnapMode::Straight { div: div / 2 },
        SnapMode::Straight { div: 2 } => SnapMode::Adaptive,
        SnapMode::Adaptive => SnapMode::Bars { count: 1 },
        SnapMode::Bars { count } if count < 4 => SnapMode::Bars { count: count * 2 },
        SnapMode::Triplet { div } if div > 2 => SnapMode::Triplet { div: div / 2 },
        SnapMode::Dotted { div } if div > 4 => SnapMode::Dotted { div: div / 2 },
        other => other,
    };
    mode_to_choice(new_mode).unwrap_or(idx)
}

/// "3" キー (Toggle Triplet): Straight ↔ Triplet (div は維持、対応無しなら no-op)。
pub fn toggle_triplet_choice(idx: u8) -> u8 {
    let mode = choice_to_mode(idx);
    let new_mode = match mode {
        SnapMode::Straight { div } if (2..=32).contains(&div) => SnapMode::Triplet { div },
        SnapMode::Triplet { div } => SnapMode::Straight { div },
        other => other,
    };
    mode_to_choice(new_mode).unwrap_or(idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_progresses_straight() {
        // "1/4" (idx 1) → "1/8" (idx 2) → "1/16" (idx 3)
        assert_eq!(narrow_choice(1), 2);
        assert_eq!(narrow_choice(2), 3);
        // 最大 "1/128" (idx 6) は no-op
        assert_eq!(narrow_choice(6), 6);
    }

    #[test]
    fn widen_progresses_straight() {
        // "1/4" (idx 1) → "1/2" (idx 0)
        assert_eq!(widen_choice(1), 0);
    }

    #[test]
    fn widen_crosses_through_adaptive_to_bars() {
        // "1/2" (idx 0) → Adaptive (16) → "1 bar" (17) → "2 bar" (18) → "4 bar" (19)
        assert_eq!(widen_choice(0), 16);
        assert_eq!(widen_choice(16), 17);
        assert_eq!(widen_choice(17), 18);
        assert_eq!(widen_choice(18), 19);
        // 最大 "4 bar" (idx 19) は no-op
        assert_eq!(widen_choice(19), 19);
    }

    #[test]
    fn narrow_crosses_back_through_adaptive_to_straight() {
        // "4 bar" (19) → "2 bar" (18) → "1 bar" (17) → Adaptive (16) → "1/2" (0)
        assert_eq!(narrow_choice(19), 18);
        assert_eq!(narrow_choice(18), 17);
        assert_eq!(narrow_choice(17), 16);
        assert_eq!(narrow_choice(16), 0);
    }

    #[test]
    fn toggle_triplet_round_trip() {
        // "1/8" (idx 2) → "1/8T" (idx 9)
        let i = toggle_triplet_choice(2);
        assert_eq!(i, 9);
        // "1/8T" → "1/8"
        assert_eq!(toggle_triplet_choice(i), 2);
    }

    #[test]
    fn toggle_triplet_no_pair_is_noop() {
        // "Adaptive" (idx 16) は no-op
        assert_eq!(toggle_triplet_choice(16), 16);
        // "1 bar" (idx 17) も no-op (Bars に triplet 対応無し)
        assert_eq!(toggle_triplet_choice(17), 17);
        // "1/4." (idx 12) Dotted も no-op
        assert_eq!(toggle_triplet_choice(12), 12);
    }

    #[test]
    fn choice_round_trip() {
        // SNAP_LABELS の全 index で choice → mode → choice が round-trip。
        for i in 0..SNAP_LABELS.len() as u8 {
            let mode = choice_to_mode(i);
            assert_eq!(mode_to_choice(mode), Some(i), "index {i}");
        }
    }

    // ---- subgrid_interval_beats ----

    fn cfg(mode: SnapMode) -> SnapConfig {
        SnapConfig {
            mode,
            enabled: true,
            min_beat_unit: 1.0 / 128.0,
            time_sig: (4, 4),
        }
    }

    fn approx(got: Option<f64>, want: f64) {
        match got {
            Some(v) => assert!((v - want).abs() < 1e-9, "got {v}, want {want}"),
            None => panic!("got None, want {want}"),
        }
    }

    #[test]
    fn subgrid_none_when_off_or_coarse() {
        // snap OFF / disabled は subdivision なし。
        assert_eq!(subgrid_interval_beats(SnapConfig::OFF, 100.0), None);
        let mut disabled = cfg(SnapMode::Straight { div: 16 });
        disabled.enabled = false;
        assert_eq!(subgrid_interval_beats(disabled, 100.0), None);
        // 拍以上に粗い直線 (1/4 = 1 拍, 1/2 = 2 拍) は 3 段目なし。
        assert_eq!(subgrid_interval_beats(cfg(SnapMode::Straight { div: 4 }), 100.0), None);
        assert_eq!(subgrid_interval_beats(cfg(SnapMode::Straight { div: 2 }), 100.0), None);
        // Bars も拍以上。
        assert_eq!(subgrid_interval_beats(cfg(SnapMode::Bars { count: 1 }), 100.0), None);
    }

    #[test]
    fn subgrid_straight_interval() {
        approx(subgrid_interval_beats(cfg(SnapMode::Straight { div: 8 }), 100.0), 0.5);
        approx(subgrid_interval_beats(cfg(SnapMode::Straight { div: 16 }), 100.0), 0.25);
        approx(subgrid_interval_beats(cfg(SnapMode::Straight { div: 32 }), 100.0), 0.125);
    }

    #[test]
    fn subgrid_triplet_interval_including_non_integer_per_beat() {
        // 1/8T = (8/3)/8 拍間隔。
        approx(
            subgrid_interval_beats(cfg(SnapMode::Triplet { div: 8 }), 100.0),
            (8.0 / 3.0) / 8.0,
        );
        // 1/4T = (8/3)/4 = 0.6667 拍 (= 1 拍に 1.5 本、非整数 per-beat だが間隔モデルで正しく描ける)。
        approx(
            subgrid_interval_beats(cfg(SnapMode::Triplet { div: 4 }), 100.0),
            (8.0 / 3.0) / 4.0,
        );
        // 1/2T = (8/3)/2 = 1.333 拍 (拍より粗い) → None。
        assert_eq!(subgrid_interval_beats(cfg(SnapMode::Triplet { div: 2 }), 100.0), None);
    }

    #[test]
    fn subgrid_dotted_uses_containing_straight_grid() {
        // 1/8. → 内包する 1/16 線 = 0.25 拍 (付点間隔 6/8=0.75 ではない)。
        approx(subgrid_interval_beats(cfg(SnapMode::Dotted { div: 8 }), 100.0), 0.25);
        // 1/16. → 1/32 線 = 0.125。
        approx(subgrid_interval_beats(cfg(SnapMode::Dotted { div: 16 }), 100.0), 0.125);
        // 1/4. → 1/8 線 = 0.5。
        approx(subgrid_interval_beats(cfg(SnapMode::Dotted { div: 4 }), 100.0), 0.5);
    }

    #[test]
    fn subgrid_adaptive_is_none() {
        // Adaptive は 3 段目ではなく `GridLines::Unit` (線 = 吸着単位) で描くので、どの zoom でも None。
        let c = cfg(SnapMode::Adaptive);
        for zoom in [0.001_f32, 1.0, 50.0, 1000.0, 100_000.0] {
            assert_eq!(subgrid_interval_beats(c, zoom), None, "zoom {zoom}");
        }
    }
}
