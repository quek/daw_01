//! トラック / クリップの色 (`docs/plan_track_clip_color.md`)。
//!
//! model (`common`) は色値を `Option<[f32; 3]>` (RGB, 不透明) でしか持たない。
//! ここ (view 層) がパレット + 継承ロジック + renderer `Color` への変換を
//! 担う。SSoT: 「導出可能な値は保存しない」ので、トラック色は `None` のとき
//! 名前に当たる表の色 (`track_color_rules`)、無ければ id から導出する (auto-assignment)。
//!
//! - `Track.color == None`  ⇒ 名前の表の色、無ければ `derived_track_color(id)` (パレット巡回)
//! - `Track.color == Some`  ⇒ ユーザー上書き
//! - `Clip.color  == None`  ⇒ 所属トラックの effective 色を継承
//! - `Clip.color  == Some`  ⇒ クリップ個別上書き

use common::model::{AutomationClip, AutomationLane, Clip, Track};
use daw_ui_renderer::Color;

use crate::track_color_rules::TrackColorRules;

/// トラック / クリップの自動割り当て + ピッカーで共有する 16 色パレット
/// (Ableton Live のデフォルトパレットを参考にした、暗背景で映える彩度高め)。
/// 値は RGB (`[f32; 3]`、不透明)。`derived_track_color` の巡回と picker
/// スウォッチ表示で同じ配列を使う。
pub const PALETTE: [[f32; 3]; 16] = [
    [0.90, 0.30, 0.30], // red
    [0.92, 0.52, 0.25], // orange
    [0.93, 0.74, 0.28], // amber
    [0.86, 0.86, 0.32], // yellow
    [0.58, 0.82, 0.34], // lime
    [0.35, 0.78, 0.42], // green
    [0.30, 0.78, 0.62], // teal
    [0.32, 0.74, 0.84], // cyan
    [0.34, 0.60, 0.90], // blue
    [0.42, 0.46, 0.90], // indigo
    [0.58, 0.42, 0.90], // violet
    [0.74, 0.40, 0.88], // purple
    [0.90, 0.42, 0.78], // magenta
    [0.90, 0.40, 0.56], // pink
    [0.60, 0.55, 0.50], // taupe
    [0.55, 0.62, 0.70], // slate
];

/// `Track.color == None` のときに id から導出する安定パレット色。
/// id は `Song::alloc_track_id` で単調増加するので、`(id - 1) % N` で
/// 連番トラックが連続パレット色になり (= 巡回割り当て)、reorder しても
/// id ベースなので色が動かない。
#[must_use]
pub fn derived_track_color(track_id: u32) -> [f32; 3] {
    derived_palette_color(track_id)
}

/// 色を持たないもの (トラック / 列) の既定色: 安定 id (1 始まり) からパレットを巡回する。並び順ではなく id
/// から導くので、並べ替えても色が動かない。
#[must_use]
pub fn derived_palette_color(id: u32) -> [f32; 3] {
    let n = PALETTE.len() as u32;
    let idx = id.saturating_sub(1) % n;
    PALETTE[idx as usize]
}

/// 列 (シーン) の実効色: 明示上書き (`Some`) か、無ければ id 由来のパレット色 (`Scene::color` の doc
/// 「`None` = パレット既定色」)。ランチャーの列見出し・色の選択窓の初期値・インスペクタのタイトルが同じ 1 本を使う。
#[must_use]
pub fn effective_scene_color(scene: &common::model::Scene) -> [f32; 3] {
    scene.color.unwrap_or_else(|| derived_palette_color(scene.id))
}

/// トラックの実効色: 明示上書き (`Some`) か、無ければ名前に当たる表の色、それも無ければ id 由来の導出色。
#[must_use]
pub fn effective_track_color(rules: &TrackColorRules, track: &Track) -> [f32; 3] {
    track.color.or_else(|| rules.color_for(&track.name)).unwrap_or_else(|| derived_track_color(track.id))
}

/// 直前のトラックの実効色 (クリップを並んだ順に描くとき、同じトラックの間は表を引き直さない)。
#[derive(Default)]
pub(crate) struct LastTrackRgb(Option<(u32, [f32; 3])>);

impl LastTrackRgb {
    pub(crate) fn of(&mut self, rules: &TrackColorRules, track: &Track) -> [f32; 3] {
        match self.0 {
            Some((id, rgb)) if id == track.id => rgb,
            _ => self.0.insert((track.id, effective_track_color(rules, track))).1,
        }
    }
}

/// クリップの実効色: 明示上書き (`Some`) か、無ければ所属トラックの実効色 `track_rgb` を継承 (クリップごとに名前の表を
/// 引き直さないよう、トラックの色は呼び手が 1 回だけ求める)。
#[must_use]
pub fn effective_clip_color(track_rgb: [f32; 3], clip: &Clip) -> [f32; 3] {
    clip.color.unwrap_or(track_rgb)
}

/// オートメーションレーンの実効色: 明示上書き (`Some`) か、無ければ対象種別ごとの
/// 識別色 (`lane_identity_color`、widget と同じ 1 本)。`effective_track_color` のレーン版。
#[must_use]
pub fn effective_lane_color(lane: &AutomationLane) -> [f32; 3] {
    lane.color.unwrap_or_else(|| {
        from_renderer(crate::widgets::arrangement::view_build::lane_identity_color(&lane.target))
    })
}

/// オートメーションクリップの実効色: 明示上書き (`Some`) か、無ければ所属レーンの実効色を
/// 継承。`effective_clip_color` のオートメーション版。
#[must_use]
pub fn effective_automation_clip_color(lane: &AutomationLane, clip: &AutomationClip) -> [f32; 3] {
    clip.color.unwrap_or_else(|| effective_lane_color(lane))
}

/// model の `[f32; 3]` を renderer `Color` (不透明) に変換。
#[must_use]
pub fn to_renderer(rgb: [f32; 3]) -> Color {
    Color::rgb(rgb[0], rgb[1], rgb[2])
}

/// renderer `Color` を model の `[f32; 3]` に変換 (alpha は捨てる)。
/// color_picker が返す `Color` を `SetTrackColor` / `SetClipColor` に積むとき使う。
#[must_use]
pub fn from_renderer(c: Color) -> [f32; 3] {
    [c.r, c.g, c.b]
}

/// color_picker のスウォッチに渡すパレット (renderer `Color` 版)。
/// `PALETTE` と 1 対 1。lazy 不要なので毎回構築 (16 要素、軽い)。
#[must_use]
pub fn palette_colors() -> Vec<Color> {
    PALETTE.iter().map(|&rgb| to_renderer(rgb)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_color_cycles_by_id_and_is_stable() {
        // id 1 と id 17 (= 1 + 16) は同じパレット先頭色。
        assert_eq!(derived_track_color(1), PALETTE[0]);
        assert_eq!(derived_track_color(17), PALETTE[0]);
        // 連番 id は連続パレット色。
        assert_eq!(derived_track_color(2), PALETTE[1]);
        assert_eq!(derived_track_color(16), PALETTE[15]);
        // id 0 (未採番 sentinel) も panic せず先頭色。
        assert_eq!(derived_track_color(0), PALETTE[0]);
    }

    /// 自分で選んだ色 > 名前の表 > id のパレット。クリップは自分の色 > トラックの色。
    #[test]
    fn effective_colors_prefer_the_override_then_the_name_then_the_id() {
        let mut rules = TrackColorRules::new(true, None);
        let mut track = crate::app::track_with(|t| t.id = 3);
        assert_eq!(effective_track_color(&rules, &track), derived_track_color(3));
        track.name = "Bass".into();
        let by_name = effective_track_color(&rules, &track);
        assert_eq!(Some(by_name), rules.color_for("Bass"));
        rules.enabled = false;
        assert_eq!(effective_track_color(&rules, &track), derived_track_color(3));
        rules.enabled = true;
        track.color = Some([0.1, 0.2, 0.3]);
        assert_eq!(effective_track_color(&rules, &track), [0.1, 0.2, 0.3]);

        let mut clip = Clip { id: 1, color: None, ..Clip::default() };
        assert_eq!(effective_clip_color(by_name, &clip), by_name);
        clip.color = Some([0.7, 0.8, 0.9]);
        assert_eq!(effective_clip_color(by_name, &clip), [0.7, 0.8, 0.9]);
    }
}
