//! シーンの見出しの、並ぶ向きに依らない部分: 中身・見た目・▶ の押せる範囲・掴んで運ぶ session・着地先の数え方。
//! ランチャー帯 (横に並ぶ) と Mixer の格子 (縦に並ぶ、`view::mixer_scene_column`) の両方がここを通る。

use super::*;

use super::parts::{interactive_indicator, push_launch_glyph};
use crate::handler::launcher_scenes::moved_order;

/// 曲のシーンの見出し (表示順)。
pub(crate) fn scene_views(app: &AppData) -> Vec<LauncherSceneView> {
    let selected = &app.cur.selection.selected_scene_ids;
    let view = |(i, s): (usize, &common::model::Scene)| LauncherSceneView {
        id: s.id,
        name: Arc::from(s.display_name(i)),
        color: crate::view::track_color::to_renderer(crate::view::track_color::effective_scene_color(s)),
        follow: s.follow.enabled,
        selected: selected.contains(&s.id),
    };
    app.cur.song_doc.song().scenes.iter().enumerate().map(view).collect()
}

/// 左端の色の幅 (px)。
const STRIPE_W: f32 = 3.0;

/// 見出し `r` の ▶ (記号の矩形 = 押せる範囲)。
#[must_use]
pub(crate) fn launch_rect(r: Rect) -> Rect {
    layout::head_launch_button_rect(Rect { x: r.x + STRIPE_W, w: (r.w - STRIPE_W).max(2.0), ..r })
}

/// 見出し 1 つを描く。`hover` / `held` = ▶ に乗っている / 押している。`font` = 名前の大きさ。
pub(crate) fn push_scene_head(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    r: Rect,
    scene: &LauncherSceneView,
    style: &ArrangementStyle,
    (hover, held): (bool, bool),
    font: f32,
) {
    let p = hctx.palette();
    // 色は左端の縦線だけ。塗り全面にしないのは、文字がクローム面の上に乗ったままになるようにするため。
    // まだ実体の無い列には付けない。
    if scene.id != 0 {
        push_filled_rect(hctx, Rect { w: STRIPE_W, ..r }, p.adapt_on(style.header_bg, scene.color));
    }
    let btn = launch_rect(r);
    let ind = interactive_indicator(p, style.header_bg, hover, held).on_chrome(p);
    push_launch_glyph(hctx, btn, ind, scene.follow);
    let x = btn.x + btn.w + 2.0;
    let label = Rect { x, w: (r.x + r.w - x).max(0.0), ..r };
    if label.w > 8.0 {
        hctx.push_text(GlyphArea {
            text: scene.name.clone(),
            left: label.x,
            top: label.y + (label.h - font * 1.2) * 0.5,
            font_size: font,
            line_height: font * 1.2,
            color: style.track_text_color,
            clip_rect: Some(label),
            ..GlyphArea::default()
        });
    }
    // 選択中のシーンは枠で示す。**セルの選択枠と同じ語彙**にするので、
    // 「いまインスペクタが何を出しているか」が面の上だけで読める。
    if scene.selected {
        push_selection_ring(hctx, r, style, CELL_RADIUS, None);
    }
}

/// シーンの見出しを掴んだ drag (並べ替え / アレンジへの持ち出し)。
#[derive(Clone, Copy, Debug)]
pub(crate) struct SceneDragSession {
    pub scene_id: u32,
    pub anchor_mouse: (f32, f32),
    pub last_mouse: (f32, f32),
    /// 修飾キー (セルの drag と同 idiom)。release フレームでは更新しない (`drag` module doc の race)。
    pub last_ctrl: bool,
    pub last_shift: bool,
    pub last_alt: bool,
}

impl SceneDragSession {
    #[must_use]
    pub(crate) fn begin(scene_id: u32, pos: (f32, f32), m: daw_ui_platform::Modifiers) -> Self {
        Self {
            scene_id,
            anchor_mouse: pos,
            last_mouse: pos,
            last_ctrl: m.ctrl,
            last_shift: m.shift,
            last_alt: m.alt,
        }
    }

    /// 押したままのフレームに、ポインタと修飾キーを写す。
    pub(crate) fn follow(&mut self, pos: (f32, f32), m: daw_ui_platform::Modifiers) {
        (self.last_mouse, self.last_ctrl, self.last_shift, self.last_alt) = (pos, m.ctrl, m.shift, m.alt);
    }

    /// クリックでなく運んでいるか。押しただけで見た目を出すと「出ているのに離しても動かない」に見えるので、
    /// 見た目も確定もここを通す。
    #[must_use]
    pub(crate) fn moved(&self) -> bool {
        let (dx, dy) = (self.last_mouse.0 - self.anchor_mouse.0, self.last_mouse.1 - self.anchor_mouse.1);
        dx.hypot(dy) >= REORDER_DRAG_THRESHOLD_PX
    }

    /// 境目 `gap` ([`reorder_gap`]) で離したら動くシーン: 掴んだものが選択に入っていれば選択の全部、なければ 1 つ。並びが
    /// 変わらないなら `None`。
    #[must_use]
    pub(crate) fn reorder(&self, scenes: &[LauncherSceneView], gap: u32) -> Option<Vec<u32>> {
        let grabbed_selection = scenes.iter().any(|s| s.id == self.scene_id && s.selected);
        let moves = |s: &&LauncherSceneView| if grabbed_selection { s.selected } else { s.id == self.scene_id };
        let ids: Vec<u32> = scenes.iter().filter(moves).map(|s| s.id).collect();
        let order: Vec<u32> = scenes.iter().map(|s| s.id).collect();
        (moved_order(&order, &ids, gap as usize) != order).then_some(ids)
    }
}

/// 並べ替えで入る境目 (`0..=scenes`、`g` = 見出し `g` の手前)。いちばん近い境目を取る。`at` = 格子の先頭の端からの
/// ポインタの距離、`len` = 格子の見えている長さ、`step` = 見出し 1 つの長さ (px)、`scroll` = 隠れている見出しの数。
///
/// 格子の外では見えている端の境目に留める (着地の線もそこに出る。外挿すると、画面の外へ入る)。
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn reorder_gap(at: f32, len: f32, step: f32, scroll: f32, scenes: usize) -> u32 {
    let rel = at.clamp(0.0, len.max(0.0)) / step.max(1.0) + scroll;
    ((rel + 0.5).floor() as u32).min(scenes as u32)
}

/// `surface` でシーンの改名を始めた直後のフレームだけ、そのシーンの表示位置 (見出しが隠れていると入力欄が出ないまま
/// 改名だけが始まるので、面はここまでスクロールする)。始めた 1 回だけなので、改名中に自分でスクロールしても戻さない。
pub(crate) fn rename_to_reveal(app: &AppData, ui: &mut Ui<'_, AppData>, surface: crate::state::RenameSurface) -> Option<usize> {
    #[derive(Default)]
    struct Seen(Option<u32>);
    let renaming = app.cur.peph.inline_rename.as_ref().and_then(|r| match r.target {
        crate::state::RenameTarget::Scene(id) if r.surface == surface => Some(id),
        _ => None,
    });
    let seen = ui.widget_state::<Seen>(daw_ui_core::WidgetId::ROOT.child((b"scene_rename_reveal", surface)));
    if seen.0 == renaming {
        return None;
    }
    seen.0 = renaming;
    app.cur.song_doc.song().scene_index(renaming?)
}
