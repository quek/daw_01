//! シーンの見出しの、並ぶ向きに依らない部分: 中身・見た目・▶ の押せる範囲・掴んで運ぶ session・着地先の数え方。
//! ランチャー帯 (横に並ぶ) と Mixer の格子 (縦に並ぶ、`view::mixer_scene_column`) の両方がここを通る。

use super::*;

use super::parts::{interactive_indicator, push_launch_glyph};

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
    /// drag 開始時の表示 index。
    pub anchor_index: u32,
    pub anchor_mouse: (f32, f32),
    pub last_mouse: (f32, f32),
    /// 修飾キー (セルの drag と同 idiom)。release フレームでは更新しない (`drag` module doc の race)。
    pub last_ctrl: bool,
    pub last_shift: bool,
    pub last_alt: bool,
}

impl SceneDragSession {
    #[must_use]
    pub(crate) fn begin(scene_id: u32, index: u32, pos: (f32, f32), m: daw_ui_platform::Modifiers) -> Self {
        Self {
            scene_id,
            anchor_index: index,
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

    /// 境目 `gap` ([`reorder_gap`]) で離したときの番号 (`Song::scenes` から抜いた後の位置)。動かないなら `None`。
    #[must_use]
    pub(crate) fn landing(&self, gap: u32) -> Option<u32> {
        let to = if gap > self.anchor_index { gap - 1 } else { gap };
        (to != self.anchor_index).then_some(to)
    }
}

/// 並べ替えで入る境目 (`0..=scenes`、`g` = 見出し `g` の手前)。いちばん近い境目を取る。`rel` = 並びの先頭からの位置
/// (見出し 1 つを 1 と数える)。着地の線はこの境目に出し、入る番号は [`SceneDragSession::landing`]。
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn reorder_gap(rel: f32, scenes: usize) -> u32 {
    ((rel.max(0.0) + 0.5).floor() as u32).min(scenes as u32)
}
