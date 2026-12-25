//! 立ち絵 group transform の合成補助（`docs/plan_tachie_group_transform.md`）。
//!
//! アプローチ X: 親グループにぶら下がる立ち絵パーツ（image 子）を z 順に
//! 1 枚のオフスクリーンテクスチャへ合成し、その 1 枚に親の 2D affine
//! （位置 / 回転 / 非一様スケール / 任意アンカー）+ opacity を 1 回かける。
//! 各子へ個別に行列をかける方式（shear が出る）を避けるための設計。
//!
//! このモジュールは GPU を触らない純粋な解決ロジックのみを持つ:
//! - [`group_active_transform`] — group track の effective transform を解決
//!   （base = `Track.group_transform`、各 param は GroupTransform lane で override）。
//! - [`group_quad_params`] — 解決済み transform を「合成済み 1 枚」へかける
//!   `TexturedQuad` パラメータ（rect / rotation / pivot / alpha）へ変換。
//!
//! GPU 合成（`Renderer::composite_scene_to_texture`）は preview_window /
//! render_video が、[`GroupChildQuad`] / [`GroupLayer`] を受け取って行う。

use common::model::{AutomationTarget, GroupTransform, GroupTransformParam, Song, Track};
use daw_ui_renderer::{Color, GlyphArea, Rect, Scene, TextHighlight, TextureHandle, TexturedQuad, VAlign};

use crate::launcher_time::RowTimeline;
use crate::video_fx::{VideoFxEngine, VideoFxRenderer};

/// 1 トラックの合成画に積む 1 アイテム。座標は合成キャンバス（= project
/// resolution、transform 拡大時は supersample 後）内の normalized 0..1。
/// 立ち絵 group の子パーツも、通常トラックの動画フレーム /
/// PiP 画像 / テキストも、すべてこの型で「トラック合成画」へ積む（SSoT）。
#[derive(Debug, Clone)]
pub enum CompositeItem {
    /// テクスチャ quad（動画フレーム / PiP 画像 / 立ち絵子パーツ）。
    Quad {
        texture: TextureHandle,
        /// 合成キャンバス内 normalized 0..1 PiP rect (x, y, w, h)。
        dest: (f32, f32, f32, f32),
        alpha: f32,
        /// rect 中心回転（radians）。
        rotation_radians: f32,
        /// r.md #98: 左右 / 上下反転。UV で反転する（[`flip_uv`]）ので texture は
        /// 1 つのまま。回転との順序は **反転 → 回転**（shader は回転前の corner で
        /// UV を引くため、反転した画を rect ごと剛体回転する）。
        flip_h: bool,
        flip_v: bool,
    },
    /// テキストオーバーレイ（canvas-normalized rect + project-px font）。合成画へ
    /// 焼き込むことで track 効果がテキストにも乗る（plan_video_fx §3）。
    Text(crate::text_compose::ActiveTextFrame),
    /// 音に反応する抽象図形 (画面全体。描くのは合成のとき — 置く px 数が決まってから)。
    Figure { device_id: u64, frame: std::sync::Arc<crate::visualizer::figure::FigureFrame> },
    /// グループの子トラックの合成画。親の合成画の中へ子の配置・効果を済ませた 1 枚として積み、
    /// 親の効果と配置 (Transform の位置・回転・拡大・不透明度) は子孫全体へ 1 回かかる。
    Track(Box<TrackComposite>),
}

/// 1 トラックの視覚合成（plan_video_fx §3 の「トラック合成画」）。動画 + PiP 画像 +
/// テキストを z 順に 1 枚の RGBA へ合成し、track 効果チェーンを 1 回かけてから配置する。
///
/// `transform == None` は identity 配置（合成画を canvas 全体 = project_box に置く）。
/// `Some` は立ち絵 group / Transform device の affine 配置（approach X: 1 枚へ合成
/// した**あと**に親 affine、shear / 二重適用なし）。`items` が単一 quad で `fx` 空・
/// `transform` None のときは、消費側が合成往復を省いて直接描く（plain トラックの
/// fast-path = 現状維持・クリスプ・無コスト）。
#[derive(Debug, Clone)]
pub struct TrackComposite {
    /// この合成の owning track id（選択判定 / デバッグ用）。
    pub track_id: u32,
    /// bottom→top の合成アイテム（canvas 空間）。
    pub items: Vec<CompositeItem>,
    /// 配置 transform。None = identity（canvas 全体）。Some = group / Transform affine。
    pub transform: Option<GroupTransform>,
    /// track 効果チェーン（解決済み実効値）。合成画 1 枚へチェーン順適用。空なら効果なし。
    pub fx: Vec<crate::video_fx::ResolvedEffect>,
    /// 選択中か（group / Transform 選択時に bounding box + anchor を描く）。
    pub selected: bool,
}

impl TrackComposite {
    /// fast-path 可否: 効果も配置 transform も無ければ、合成往復せず item を直接描ける。
    #[must_use]
    pub fn is_passthrough(&self) -> bool {
        self.fx.is_empty() && self.transform.is_none()
    }
}

/// group track の「現在 effective な」 transform を解決する。
///
/// base = `Track.group_transform`、各 param に `GroupTransform(param)` lane が
/// あればその beat 値（plain 単位）で override。`group_transform` も lane も
/// 無ければ `None`（= visual transform 非アクティブ → 子は通常レイヤーとして
/// 描く）。`TrackBuiltin` と同じく clip 非依存。
pub fn group_active_transform(
    group_track: &Track,
    song: &Song,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> Option<GroupTransform> {
    let has_lane = group_track
        .automation_lanes
        .iter()
        .any(|l| matches!(l.target, AutomationTarget::GroupTransform(_)));
    // docs/plan_modulation_routing_redesign.md §3.1: GroupTransform param を
    // 変調する routing があれば lane / group_transform が無くても transform を
    // アクティブにする (lane-free モジュレーション)。
    let has_mod = group_track
        .mod_routings
        .iter()
        .any(|r| matches!(r.target, AutomationTarget::GroupTransform(_)));
    if group_track.group_transform.is_none() && !has_lane && !has_mod {
        return None;
    }
    let mut t = group_track.group_transform.unwrap_or_default();
    let resolve = |param: GroupTransformParam, fallback: f32| -> f32 {
        let target = AutomationTarget::GroupTransform(param);
        // base = lane があれば lane 値 (plain)、無ければ group_transform の値。
        // そこに当該 GroupTransform 変調を正規化領域で合成 (lane 無しでも)。
        // r.md #87: lane の値はレーン行の主導権で供給元が変わる (アレンジ行は
        // song 拍で `lane.clips`、ランチャー行はセル 1 つ、停止中は既定値)。
        let base = match group_track.automation_lanes.iter().find(
            |l| matches!(l.target, AutomationTarget::GroupTransform(p) if p == param),
        ) {
            Some(lane) => rows.lane_value(group_track.id, lane, song),
            None => f64::from(fallback),
        };
        common::automation::apply_modulation_with_plane(
            &target,
            base,
            &group_track.mod_routings,
            mod_plane,
        ) as f32
    };
    t.x = resolve(GroupTransformParam::X, t.x);
    t.y = resolve(GroupTransformParam::Y, t.y);
    t.rotation_radians = resolve(GroupTransformParam::Rotation, t.rotation_radians);
    t.scale_x = resolve(GroupTransformParam::ScaleX, t.scale_x);
    t.scale_y = resolve(GroupTransformParam::ScaleY, t.scale_y);
    t.anchor_x = resolve(GroupTransformParam::AnchorX, t.anchor_x);
    t.anchor_y = resolve(GroupTransformParam::AnchorY, t.anchor_y);
    t.opacity = resolve(GroupTransformParam::Opacity, t.opacity);
    Some(t)
}

/// `parent_group_id` を誰かが指していれば「グループ」（派生判定。`Track::kind`
/// のような型フィールドは持たない）。`AppData::is_group_track` の song-level 版で、
/// preview（runner）と export（render_video）が同一述語を共有する SSoT（§5.6）。
pub fn is_group_track(song: &Song, track_id: u32) -> bool {
    song.tracks.iter().any(|t| t.parent_group_id == Some(track_id))
}

/// track が image / video / text クリップを 1 つでも持つか（§5.6 visual 判定の部品）。
/// v35 (r.md #87): ランチャーのセルも数える (`Track::all_clips`) — 視覚素材が
/// セルにしか無い group も合成対象になる。セルが空なら従来と同じ結果。
fn track_has_visual_clip(track: &Track, song: &Song) -> bool {
    use common::model::ClipContent;
    track.all_clips().any(|c| {
        matches!(
            song.clip_contents.get(&c.content_id),
            Some(ClipContent::Image(_))
                | Some(ClipContent::Video(_))
                | Some(ClipContent::Text(_))
        )
    })
}

/// §5.6 visual グループ判定: group 自身が `group_transform` データを持つ、または
/// subtree（`parent_group_id` 再帰）に image / video / text クリップを持つ track が
/// 1 つでもあれば true。`AppData::group_has_visual_content` の song-level 版（SSoT）。
/// cycle 安全のため track 数で hop を打ち切る BFS。root 自身も検査対象。
pub fn group_has_visual_content(song: &Song, group_track_id: u32) -> bool {
    let Some(group) = song.track_by_id(group_track_id) else {
        return false;
    };
    if group.group_transform.is_some() || track_has_visual_clip(group, song) {
        return true;
    }
    let mut seen = vec![group_track_id];
    let mut frontier = vec![group_track_id];
    let mut hops = 0;
    while !frontier.is_empty() {
        hops += 1;
        if hops > song.tracks.len() + 1 {
            break;
        }
        let mut next = Vec::new();
        for &pid in &frontier {
            for t in &song.tracks {
                if t.parent_group_id == Some(pid) && !seen.contains(&t.id) {
                    if track_has_visual_clip(t, song) {
                        return true;
                    }
                    seen.push(t.id);
                    next.push(t.id);
                }
            }
        }
        frontier = next;
    }
    false
}

/// トラックを親グループの木に組む (bottom→top)。`make(track, children)` は子 (bottom→top、組んだもの) を受け取って
/// そのトラックの節を返す (何も映さないなら `None`)。実効的に無効なトラックは子孫ごと入れない (r.md #131)。
/// 親子が循環していても止まる (深さをトラック数で打ち切る)。
pub(crate) fn nest_tracks<T>(song: &Song, mut make: impl FnMut(&Track, Vec<T>) -> Option<T>) -> Vec<T> {
    use std::collections::HashMap;
    let enabled = song.effectively_enabled_mask();
    let on: Vec<&Track> = song.tracks.iter().zip(&enabled).filter(|&(_, &e)| e).map(|(t, _)| t).collect();
    let mut children: HashMap<u32, Vec<&Track>> = HashMap::new();
    let mut roots = Vec::new();
    for &t in &on {
        match t.parent_group_id.filter(|p| on.iter().any(|o| o.id == *p)) {
            Some(p) => children.entry(p).or_default().push(t),
            None => roots.push(t),
        }
    }
    fn build<'a, T>(
        t: &'a Track,
        children: &std::collections::HashMap<u32, Vec<&'a Track>>,
        depth: usize,
        make: &mut impl FnMut(&Track, Vec<T>) -> Option<T>,
    ) -> Option<T> {
        let kids = match children.get(&t.id) {
            Some(kids) if depth > 0 => kids.iter().rev().filter_map(|k| build(k, children, depth - 1, make)).collect(),
            _ => Vec::new(),
        };
        make(t, kids)
    }
    let depth = song.tracks.len();
    roots.iter().rev().filter_map(|t| build(t, &children, depth, &mut make)).collect()
}

/// 解決済み group transform を、合成済み 1 枚にかける `TexturedQuad` の
/// パラメータへ変換する純粋関数。
///
/// `box_xywh` = 合成テクスチャが `scale = 1 / pos = 0` のとき占める矩形
/// （screen px）。preview では letterbox された project_box、export では
/// `(0, 0, out_w, out_h)`。`pos` / `anchor` は project-normalized（0..1）。
///
/// 合成済みテクスチャは軸整列した矩形コンテンツなので、`T·R·S`（非一様
/// scale + 任意 anchor）は「rect（位置 + 非一様スケール）+ pivot 回転」で
/// 完全表現できる（`R·S(矩形)` = 回転した矩形 = pivot 回転 rect）。
///
/// 返り値: `(rect_x, rect_y, rect_w, rect_h, rotation_radians, pivot_x, pivot_y, alpha)`。
/// `pivot_*` は rect 左上相対 px（`TexturedQuad.rotation_pivot = Some`）。
pub fn group_quad_params(
    t: &GroupTransform,
    box_xywh: (f32, f32, f32, f32),
) -> (f32, f32, f32, f32, f32, f32, f32, f32) {
    let (bx, by, bw, bh) = box_xywh;
    let rect_w = t.scale_x * bw;
    let rect_h = t.scale_y * bh;
    // scale = 1 のときのアンカー screen 位置（box 内 normalized anchor）。
    let anchor_sx = bx + t.anchor_x * bw;
    let anchor_sy = by + t.anchor_y * bh;
    // rect 左上 = anchor_screen + pos*box − anchor*rect（アンカー中心に拡縮）。
    let rect_x = anchor_sx + t.x * bw - t.anchor_x * rect_w;
    let rect_y = anchor_sy + t.y * bh - t.anchor_y * rect_h;
    // pivot は scale 後 rect 内のアンカー位置（rect 左上相対 px）。
    let pivot_x = t.anchor_x * rect_w;
    let pivot_y = t.anchor_y * rect_h;
    (
        rect_x,
        rect_y,
        rect_w,
        rect_h,
        t.rotation_radians,
        pivot_x,
        pivot_y,
        t.opacity,
    )
}

/// canvas-normalized（0..1、立ち絵パーツ / image PiP 系）↔ preview screen px
/// の写像。通常の image / text overlay は canvas == project_box（恒等 affine、
/// rotation 0）。active group の子は親 group の affine（[`group_quad_params`] の
/// rect + pivot 回転）を合成する。選択オーバーレイの **描画 / hit-test / drag
/// 逆写像が同じ 1 つの写像を共有する**（SSoT）ので、子が group 変形しても
/// ハンドルがレンダリング結果に追従する（`docs/plan_tachie_group_transform.md`
/// option A）。アプローチ X は shear が出ないので、child rotation = 0 の子矩形は
/// この写像で厳密に「回転した長方形」になる。
#[derive(Debug, Clone, Copy)]
pub struct CanvasMap {
    /// canvas-norm `(0, 0)` が写る pre-rotation screen 原点（px）。
    pub origin: (f32, f32),
    /// canvas 全体（`u = v = 1`）の screen px サイズ。
    pub size: (f32, f32),
    /// canvas 軸が screen 上で回る角度（rad、= group_rot）。通常 overlay は 0。
    pub rotation: f32,
    /// 回転中心（screen px、= group の pivot / anchor）。`rotation == 0` なら未使用。
    pub pivot: (f32, f32),
}

impl CanvasMap {
    /// 通常 overlay 用の恒等写像（canvas == project_box、回転なし）。
    pub fn project(project_box: (f32, f32, f32, f32)) -> Self {
        Self {
            origin: (project_box.0, project_box.1),
            size: (project_box.2.max(1.0), project_box.3.max(1.0)),
            rotation: 0.0,
            pivot: (0.0, 0.0),
        }
    }

    /// この写像の中に置いた Transform `t` のトラックの中身の写像。子の回転は親の中身の px で解くので、親の拡大が
    /// 一様 (scale_x == scale_y) なら描画と完全一致する。非一様なら実際の絵は剪断され、写像は回転長方形で近似する。
    pub fn child(&self, t: &GroupTransform) -> Self {
        let (rx, ry, rw, rh, rot, px, py, _) = group_quad_params(t, (0.0, 0.0, self.size.0, self.size.1));
        // 子の pivot (親の中身の px) を画面へ写し、回転前の原点は pivot からの相対位置を保つ。
        let (lpx, lpy) = (rx + px, ry + py);
        let pivot = self.to_screen(lpx / self.size.0, lpy / self.size.1);
        Self {
            origin: (pivot.0 - px, pivot.1 - py),
            size: (rw.max(1.0), rh.max(1.0)),
            rotation: self.rotation + rot,
            pivot,
        }
    }

    /// canvas-norm `(u, v)` → screen px。
    pub fn to_screen(&self, u: f32, v: f32) -> (f32, f32) {
        let pre = (self.origin.0 + u * self.size.0, self.origin.1 + v * self.size.1);
        if self.rotation == 0.0 {
            return pre;
        }
        let (s, c) = self.rotation.sin_cos();
        let lx = pre.0 - self.pivot.0;
        let ly = pre.1 - self.pivot.1;
        (self.pivot.0 + lx * c - ly * s, self.pivot.1 + lx * s + ly * c)
    }

    /// screen px → canvas-norm（[`to_screen`](Self::to_screen) の逆）。drag delta
    /// の逆写像に使う（pivot まわりの平行移動は delta の差分で相殺される）。
    pub fn from_screen(&self, sx: f32, sy: f32) -> (f32, f32) {
        let pre = if self.rotation == 0.0 {
            (sx, sy)
        } else {
            let (s, c) = self.rotation.sin_cos();
            let lx = sx - self.pivot.0;
            let ly = sy - self.pivot.1;
            // 逆回転（-rotation）。
            (self.pivot.0 + lx * c + ly * s, self.pivot.1 - lx * s + ly * c)
        };
        ((pre.0 - self.origin.0) / self.size.0, (pre.1 - self.origin.1) / self.size.1)
    }
}

/// `src` を `canvas` に aspect-fit（レターボックス）した **normalized 0..1** rect を返す。
/// 動画フレームをトラック合成キャンバス内に収めるのに使う（PiP 画像は
/// 既に normalized なので不要）。`canvas`/`src` は px 寸法。
#[must_use]
pub fn aspect_fit_norm(canvas: (f32, f32), src: (f32, f32)) -> (f32, f32, f32, f32) {
    let (cw, ch) = (canvas.0.max(1.0), canvas.1.max(1.0));
    let (sw, sh) = (src.0.max(1.0), src.1.max(1.0));
    let scale = (cw / sw).min(ch / sh);
    let w = sw * scale;
    let h = sh * scale;
    let x = (cw - w) * 0.5;
    let y = (ch - h) * 0.5;
    (x / cw, y / ch, w / cw, h / ch)
}

/// 合成キャンバスの解像度を決める（§8.1 案 B supersample）。
///
/// 親が拡大（scale > 1）すると project 解像度で合成した 1 枚が引き伸ばされて
/// ボケる。max scale に応じて 1× / 2× / 4× で合成解像度を上げ、テクセル密度を
/// 稼ぐ。pool churn（gui_01 のサイズ別 target cache）を避けるため 2 の冪に
/// 量子化し、安全なテクスチャ上限でクランプする。group quad の配置 math
/// （[`group_quad_params`]）はキャンバス解像度に依存しない（uv 0..1 で全体を
/// サンプルするだけ）ので、ここは「何テクセルで焼くか」だけを決める。
pub fn group_composite_canvas(proj: (u32, u32), t: &GroupTransform) -> (u32, u32) {
    const MAX_DIM: u32 = 8192;
    let s = t.scale_x.max(t.scale_y);
    let ss: u32 = if s > 2.0 {
        4
    } else if s > 1.0 {
        2
    } else {
        1
    };
    let w = proj.0.saturating_mul(ss).clamp(1, MAX_DIM);
    let h = proj.1.saturating_mul(ss).clamp(1, MAX_DIM);
    (w, h)
}

/// r.md #98: 反転フラグ → `TexturedQuad` の `(uv_min, uv_max)`。
///
/// 反転は texture を作り直さず UV で行う。shader (`texture.wgsl`) は
/// `uv = uv_min + corner * (uv_max - uv_min)` を **回転前の corner** で引くので、
/// `uv_min.x > uv_max.x` にすれば左端の corner が texture 右端をサンプルする =
/// 左右反転。回転はその後に rect 中心 (pivot) 基準でかかるため、合成順は
/// 「反転 → 回転」で固定（Resolve / Premiere の Flip + Rotation と同じ）。
#[must_use]
pub fn flip_uv(flip_h: bool, flip_v: bool) -> ((f32, f32), (f32, f32)) {
    let (u0, u1) = if flip_h { (1.0, 0.0) } else { (0.0, 1.0) };
    let (v0, v1) = if flip_v { (1.0, 0.0) } else { (0.0, 1.0) };
    ((u0, v0), (u1, v1))
}

/// [`CompositeItem::Quad`] 1 件を `rect` (px) に置く `TexturedQuad`。passthrough
/// (screen px) と合成 canvas (canvas px) の両分岐がここを通る（反転 / 回転の
/// 適用の仕方が 2 経路で食い違わないための単一の口）。
fn item_quad(
    rect: Rect,
    texture: TextureHandle,
    alpha: f32,
    rotation_radians: f32,
    flip_h: bool,
    flip_v: bool,
) -> TexturedQuad {
    let (uv_min, uv_max) = flip_uv(flip_h, flip_v);
    TexturedQuad {
        rect,
        texture,
        alpha,
        uv_min,
        uv_max,
        clip_rect: None,
        rotation_radians,
        rotation_pivot: None,
    }
}

/// 抽象図形を `rect` (px) いっぱいに置く。描く解像度は置く大きさまで (`limit` を超えない) — 小さい preview で
/// プロジェクトの解像度ぶん描かない。
fn push_figure<R: VideoFxRenderer>(
    scene: &mut Scene,
    renderer: &mut R,
    fx_engine: &mut VideoFxEngine,
    device_id: u64,
    frame: &std::sync::Arc<crate::visualizer::figure::FigureFrame>,
    rect: (f32, f32, f32, f32),
    limit: (u32, u32),
) {
    let px = |v: f32, max: u32| (v.round().max(1.0) as u32).min(max.max(1));
    let place = (px(rect.2, limit.0), px(rect.3, limit.1));
    if let Some(texture) = fx_engine.figures.draw(renderer, device_id, frame, place) {
        scene.push_textured_quad(item_quad(Rect::new(rect.0, rect.1, rect.2, rect.3), texture, 1.0, 0.0, false, false));
    }
}

/// 1 [`TrackComposite`] を `scene` に描く
/// **preview / export 共通の SSoT 経路**。
///
/// - `is_passthrough`（効果も配置 transform も無い plain track）: items を `project_box`
///   内 screen/canvas px へ直接描く（合成往復なし・クリスプ・無コスト）。
/// - さもなくば: items を canvas（`group_composite_canvas`、transform 拡大時 supersample）へ
///   1 枚合成 → track 効果チェーンを `apply_chain` → 配置 transform（identity = `project_box`
///   全体 / group affine = approach X）で 1 quad push。
///
/// 選択オーバーレイ（bounding box / handle）は含まない（preview のみが別途描く）。
/// `proj_res` は合成キャンバス基準解像度（preview = `Song.video_resolution`、export =
/// 出力解像度）。`project_box` は配置先 px 矩形（preview = letterbox 区域、export =
/// `(0,0,out_w,out_h)`）。
pub(crate) fn composite_and_place<R: VideoFxRenderer>(
    tc: &TrackComposite,
    project_box: (f32, f32, f32, f32),
    proj_res: (u32, u32),
    renderer: &mut R,
    fx_engine: &mut VideoFxEngine,
    scene: &mut Scene,
) {
    if tc.is_passthrough() {
        let pscale = if proj_res.0 == 0 {
            1.0
        } else {
            project_box.2 / proj_res.0 as f32
        };
        for item in &tc.items {
            match item {
                CompositeItem::Quad { texture, dest, alpha, rotation_radians, flip_h, flip_v } => {
                    if *alpha <= 0.0 {
                        continue;
                    }
                    scene.push_textured_quad(item_quad(
                        Rect::new(
                            project_box.0 + dest.0 * project_box.2,
                            project_box.1 + dest.1 * project_box.3,
                            dest.2 * project_box.2,
                            dest.3 * project_box.3,
                        ),
                        *texture,
                        *alpha,
                        *rotation_radians,
                        *flip_h,
                        *flip_v,
                    ));
                }
                CompositeItem::Text(tf) => push_text_glyph(scene, tf, project_box, pscale),
                CompositeItem::Figure { device_id, frame } => {
                    push_figure(scene, renderer, fx_engine, *device_id, frame, project_box, proj_res);
                }
                CompositeItem::Track(child) => composite_and_place(child, project_box, proj_res, renderer, fx_engine, scene),
            }
        }
        return;
    }
    if tc.items.is_empty() {
        return; // 効果/transform はあるが描く素材が無い（選択 group の overlay は呼び側）。
    }
    let (proj_w, proj_h) = proj_res;
    let (cw, ch) = match tc.transform {
        Some(t) => group_composite_canvas((proj_w, proj_h), &t),
        None => (proj_w.max(1), proj_h.max(1)),
    };
    let canvas_scale = cw as f32 / proj_w.max(1) as f32;
    let mut sub = Scene::new();
    for item in &tc.items {
        match item {
            CompositeItem::Quad { texture, dest, alpha, rotation_radians, flip_h, flip_v } => {
                sub.push_textured_quad(item_quad(
                    Rect::new(
                        dest.0 * cw as f32,
                        dest.1 * ch as f32,
                        dest.2 * cw as f32,
                        dest.3 * ch as f32,
                    ),
                    *texture,
                    *alpha,
                    *rotation_radians,
                    *flip_h,
                    *flip_v,
                ));
            }
            CompositeItem::Text(tf) => {
                push_text_glyph(&mut sub, tf, (0.0, 0.0, cw as f32, ch as f32), canvas_scale);
            }
            CompositeItem::Figure { device_id, frame } => {
                push_figure(&mut sub, renderer, fx_engine, *device_id, frame, (0.0, 0.0, cw as f32, ch as f32), (cw, ch));
            }
            // 子の合成は親の合成画より先に GPU へ出る (`fx_composite_scene` は即 submit) ので、親の 1 枚から引ける。
            CompositeItem::Track(child) => {
                composite_and_place(child, (0.0, 0.0, cw as f32, ch as f32), proj_res, renderer, fx_engine, &mut sub);
            }
        }
    }
    let handle = match renderer.fx_composite_scene(&sub, cw, ch) {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, track = tc.track_id, "composite track 合成失敗");
            return;
        }
    };
    let handle = if tc.fx.is_empty() {
        handle
    } else {
        fx_engine.apply_chain(renderer, handle, cw, ch, &tc.fx, u64::from(tc.track_id))
    };
    match tc.transform {
        Some(t) => {
            let (rx, ry, rw, rh, rot, px, py, alpha) = group_quad_params(&t, project_box);
            if rw > 0.0 && rh > 0.0 && alpha > 0.0 {
                scene.push_textured_quad(TexturedQuad {
                    rect: Rect::new(rx, ry, rw, rh),
                    texture: handle,
                    alpha,
                    uv_min: (0.0, 0.0),
                    uv_max: (1.0, 1.0),
                    clip_rect: None,
                    rotation_radians: rot,
                    rotation_pivot: Some((px, py)),
                });
            }
        }
        None => {
            scene.push_textured_quad(TexturedQuad {
                rect: Rect::new(project_box.0, project_box.1, project_box.2, project_box.3),
                texture: handle,
                alpha: 1.0,
                uv_min: (0.0, 0.0),
                uv_max: (1.0, 1.0),
                clip_rect: None,
                rotation_radians: 0.0,
                rotation_pivot: None,
            });
        }
    }
}

/// 1 つの [`crate::text_compose::ActiveTextFrame`] を `box_xywh`（px 領域）内に
/// `font_scale`（project px → 出力 px）でスケールして `scene` に push する。fast-path
/// （box = `project_box` の screen px、scale = box幅/proj幅）と、トラック合成画への
/// 焼き込み（box = `(0,0,cw,ch)` の canvas px、scale = canvas/proj）で共有する。
pub(crate) fn push_text_glyph(
    scene: &mut Scene,
    tf: &crate::text_compose::ActiveTextFrame,
    box_xywh: (f32, f32, f32, f32),
    font_scale: f32,
) {
    if tf.alpha <= 0.0 || tf.text.is_empty() {
        return;
    }
    let rx = box_xywh.0 + tf.x * box_xywh.2;
    let ry = box_xywh.1 + tf.y * box_xywh.3;
    let rw = tf.w * box_xywh.2;
    let rh = tf.h * box_xywh.3;
    let font_size = (tf.font_size_px * font_scale).max(1.0);
    let line_height = font_size * 1.2;
    let rgba = |c: [f32; 4], k: f32| Color::rgba(c[0] * k, c[1] * k, c[2] * k, c[3] * tf.alpha);
    let (fill, outline) = (rgba(tf.fill_color, 1.0), rgba(tf.outline_color, 1.0));
    // 歌詞の字幕 (P7): 歌った所 = 塗り色 / 縁の色、まだの所 = それを暗くした色。
    const UNSUNG: f32 = 0.45;
    let highlight = tf.sung_chars.map(|upto_chars| TextHighlight { upto_chars, color: fill, outline_color: outline });
    let fill = if highlight.is_some() { rgba(tf.fill_color, UNSUNG) } else { fill };
    let shadow = Color::rgba(
        tf.shadow_color[0],
        tf.shadow_color[1],
        tf.shadow_color[2],
        tf.shadow_color[3] * tf.alpha,
    );
    scene.push_text(GlyphArea {
        text: tf.text.clone(),
        // 空文字列は renderer default フォント (= None)、指定があればそのファミリ。
        font_family: if tf.font_family.is_empty() {
            None
        } else {
            Some(tf.font_family.clone())
        },
        left: rx,
        top: ry,
        font_size,
        line_height,
        color: fill,
        clip_rect: None,
        outline_color: outline,
        outline_width_px: tf.outline_width_px * font_scale,
        shadow_color: shadow,
        shadow_offset_px: (tf.shadow_offset_px.0 * font_scale, tf.shadow_offset_px.1 * font_scale),
        shadow_blur_px: tf.shadow_blur_px * font_scale,
        rotation_radians: tf.rotation_radians,
        // box 内アライメント (実 glyph 幅でレンダラが配置)。
        box_width: Some(rw),
        box_height: Some(rh),
        align_h: crate::text_compose::halign_for(tf.align),
        align_v: VAlign::Center,
        highlight,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident() -> GroupTransform {
        GroupTransform::default()
    }

    #[test]
    fn aspect_fit_norm_letterbox_and_pillarbox() {
        // 16:9 source into 4:3 canvas → 上下バー (height < 1、横は全幅)。
        let (x, y, w, h) = aspect_fit_norm((640.0, 480.0), (1920.0, 1080.0));
        assert!((x - 0.0).abs() < 1e-4, "x={x}");
        assert!((w - 1.0).abs() < 1e-4, "w={w}");
        assert!((h - 0.75).abs() < 1e-3, "h={h}"); // 360/480
        assert!((y - 0.125).abs() < 1e-3, "y={y}"); // 60/480
        // 9:16 portrait into 4:3 landscape → 左右バー (width < 1、縦は全高)。
        let (x, y, w, h) = aspect_fit_norm((640.0, 480.0), (1080.0, 1920.0));
        assert!((y - 0.0).abs() < 1e-4, "y={y}");
        assert!((h - 1.0).abs() < 1e-4, "h={h}");
        assert!((w - 0.421875).abs() < 1e-3, "w={w}"); // 270/640
        assert!((x - 0.289_062_5).abs() < 1e-3, "x={x}"); // 185/640
    }

    #[test]
    fn composite_canvas_supersamples_on_scale_up() {
        let proj = (1920, 1080);
        // 等倍は project 解像度のまま。
        assert_eq!(group_composite_canvas(proj, &ident()), (1920, 1080));
        let mut t = ident();
        t.scale_x = 1.5;
        assert_eq!(group_composite_canvas(proj, &t), (3840, 2160)); // 2×
        t.scale_x = 3.0;
        // 4× だが 8192 上限でクランプ（7680 は OK、4320 も OK）。
        assert_eq!(group_composite_canvas(proj, &t), (7680, 4320));
    }

    #[test]
    fn identity_maps_rect_to_box() {
        // scale=1, pos=0, anchor=0.5 → rect = box そのもの、pivot = 中心。
        let (rx, ry, rw, rh, rot, px, py, a) =
            group_quad_params(&ident(), (100.0, 50.0, 400.0, 300.0));
        assert!((rx - 100.0).abs() < 1e-4);
        assert!((ry - 50.0).abs() < 1e-4);
        assert!((rw - 400.0).abs() < 1e-4);
        assert!((rh - 300.0).abs() < 1e-4);
        assert_eq!(rot, 0.0);
        assert!((px - 200.0).abs() < 1e-4); // 0.5 * 400
        assert!((py - 150.0).abs() < 1e-4); // 0.5 * 300
        assert!((a - 1.0).abs() < 1e-4);
    }

    #[test]
    fn scale_about_anchor_keeps_anchor_fixed() {
        // anchor=(0.5,0.5), scale=2 → アンカー screen 位置は不変、rect は 2 倍。
        let mut t = ident();
        t.scale_x = 2.0;
        t.scale_y = 2.0;
        let box_xywh = (0.0, 0.0, 400.0, 300.0);
        let (rx, ry, rw, rh, _, _, _, _) = group_quad_params(&t, box_xywh);
        // アンカー screen = (200,150)。rect 中心 = rx+rw/2 / ry+rh/2 が一致するはず。
        assert!((rx + rw / 2.0 - 200.0).abs() < 1e-4);
        assert!((ry + rh / 2.0 - 150.0).abs() < 1e-4);
        assert!((rw - 800.0).abs() < 1e-4);
        assert!((rh - 600.0).abs() < 1e-4);
    }

    #[test]
    fn position_offset_is_box_relative() {
        // pos=(0.25,0) → rect が box 幅の 0.25 倍だけ右へ。
        let mut t = ident();
        t.x = 0.25;
        let (rx, _, _, _, _, _, _, _) = group_quad_params(&t, (0.0, 0.0, 400.0, 300.0));
        assert!((rx - 100.0).abs() < 1e-4); // 0.25 * 400
    }

    #[test]
    fn canvas_map_project_is_identity_affine() {
        // 通常 overlay: canvas == project_box、回転なし。
        let pb = (100.0, 50.0, 400.0, 300.0);
        let m = CanvasMap::project(pb);
        assert_eq!(m.to_screen(0.0, 0.0), (100.0, 50.0));
        assert_eq!(m.to_screen(1.0, 1.0), (500.0, 350.0));
        // round-trip。
        let (u, v) = m.from_screen(300.0, 200.0);
        assert!((u - 0.5).abs() < 1e-4 && (v - 0.5).abs() < 1e-4);
    }

    #[test]
    fn canvas_map_group_matches_quad_and_round_trips() {
        // group affine（pos + 非一様 scale + 任意 anchor + 回転）。
        let mut t = ident();
        t.x = 0.1;
        t.y = -0.2;
        t.scale_x = 1.4;
        t.scale_y = 0.8;
        t.anchor_x = 0.3;
        t.anchor_y = 0.7;
        t.rotation_radians = 0.5;
        let pb = (0.0, 0.0, 400.0, 300.0);
        let m = CanvasMap::project(pb).child(&t);
        // canvas-norm のアンカー (= 子 PiP が乗る canvas の anchor) は group の
        // pivot へ写る（回転・スケールの中心 = quad の pivot）。
        let (ax, ay) = m.to_screen(t.anchor_x, t.anchor_y);
        assert!((ax - m.pivot.0).abs() < 1e-3 && (ay - m.pivot.1).abs() < 1e-3);
        // 任意点の round-trip（drag 逆写像が成立する保証）。
        for &(u, v) in &[(0.0, 0.0), (1.0, 1.0), (0.25, 0.8), (0.6, 0.1)] {
            let (sx, sy) = m.to_screen(u, v);
            let (ru, rv) = m.from_screen(sx, sy);
            assert!((ru - u).abs() < 1e-3, "u {u} -> {ru}");
            assert!((rv - v).abs() < 1e-3, "v {v} -> {rv}");
        }
    }

    #[test]
    fn canvas_map_group_corner_matches_overlay_rotate_pt() {
        // CanvasMap::to_screen で写した子矩形の隅が、preview の group overlay
        // が使う rotate_pt（quad と同一）と一致することを確認する。
        let mut t = ident();
        t.scale_x = 2.0;
        t.scale_y = 1.5;
        t.rotation_radians = 0.3;
        let pb = (10.0, 20.0, 320.0, 240.0);
        let (rx, ry, rw, rh, rot, px, py, _) = group_quad_params(&t, pb);
        let pivx = rx + px;
        let pivy = ry + py;
        let (sin_r, cos_r) = rot.sin_cos();
        // quad の右下隅 (canvas-norm (1,1)) を rotate_pt で。
        let lx = (rx + rw) - pivx;
        let ly = (ry + rh) - pivy;
        let expect = (pivx + lx * cos_r - ly * sin_r, pivy + lx * sin_r + ly * cos_r);
        let m = CanvasMap::project(pb).child(&t);
        let got = m.to_screen(1.0, 1.0);
        assert!((got.0 - expect.0).abs() < 1e-3 && (got.1 - expect.1).abs() < 1e-3);
    }

    /// 入れ子のグループ: 子の中身の点は「子の合成画の中の位置 → 親の合成画の中の位置 → 画面」と 2 段で描かれる。
    /// 入れ子の写像 (`child` の `child`) がその 2 段と同じ所へ写すこと (枠とハンドルが絵に重なる保証)。
    #[test]
    fn nested_canvas_map_matches_two_stage_drawing() {
        let mut outer = ident();
        outer.x = 0.05;
        outer.scale_x = 0.8;
        outer.scale_y = 0.8; // 親の非一様拡大は子の回転を剪断する (写像は回転長方形のまま = 近似) ので一様で見る
        outer.anchor_x = 0.2;
        outer.rotation_radians = 0.4;
        let mut inner = ident();
        inner.y = 0.1;
        inner.scale_x = 1.3;
        inner.scale_y = 0.9;
        inner.anchor_y = 0.8;
        inner.rotation_radians = -0.7;
        let pb = (10.0, 20.0, 640.0, 360.0);
        let canvas = (1280.0_f32, 720.0_f32); // 親の合成画の px (書き出し解像度相当、画面とは別の大きさ)
        let nested = CanvasMap::project(pb).child(&outer).child(&inner);
        let outer_on_screen = CanvasMap::project(pb).child(&outer);
        let inner_in_canvas = CanvasMap::project((0.0, 0.0, canvas.0, canvas.1)).child(&inner);
        for &(u, v) in &[(0.0, 0.0), (1.0, 0.0), (0.3, 0.9), (0.7, 0.4)] {
            let (cx, cy) = inner_in_canvas.to_screen(u, v);
            let want = outer_on_screen.to_screen(cx / canvas.0, cy / canvas.1);
            let got = nested.to_screen(u, v);
            assert!((got.0 - want.0).abs() < 1e-2 && (got.1 - want.1).abs() < 1e-2, "({u},{v}): {got:?} vs {want:?}");
        }
    }

    #[test]
    fn none_transform_is_inactive() {
        let mut track = crate::app::track_with(|t| t.id = 7);
        let song = Song::default();
        assert!(group_active_transform(&track, &song, &RowTimeline::preview(0.0), common::mod_plane::ModPlaneRef::default()).is_none());
        track.group_transform = Some(ident());
        assert!(group_active_transform(&track, &song, &RowTimeline::preview(0.0), common::mod_plane::ModPlaneRef::default()).is_some());
    }

    /// 子トラックを 1 本ぶら下げた group を作る。`visual` なら子に image clip を、
    /// さもなくば clip 無し（純 audio バス）を付ける。group_transform は未設定。
    fn song_with_group(visual: bool) -> (Song, u32) {
        use common::model::{Clip, ClipContent, ImageContent, ImageEvent, ImageSource, ImageSourcePath};
        let mut song = Song::default();
        let group_id = song.alloc_track_id();
        song.tracks.push(crate::app::track_with(|t| {
            t.id = group_id;
            t.name = "G".into();
        }));
        let child_id = song.alloc_track_id();
        let mut child = crate::app::track_with(|t| {
            t.id = child_id;
            t.name = "child".into();
            t.parent_group_id = Some(group_id);
        });
        if visual {
            let img_id = song.alloc_image_source_id();
            song.media.image_sources.insert(
                img_id,
                ImageSource {
                    path: ImageSourcePath::Absolute("/tmp/x.png".into()),
                    name: "x.png".into(),
                    width: 100,
                    height: 100,
                    format: "Png".into(),
                },
            );
            let cid = song.alloc_content_id();
            song.clip_contents.insert(
                cid,
                ClipContent::Image(ImageContent {
                    events: vec![ImageEvent {
                        source_id: img_id,
                        event_start_in_clip_beats: 0.0,
                        event_length_beats: 8.0,
                        x: 0.1,
                        y: 0.1,
                        w: 0.5,
                        h: 0.5,
                        opacity: 1.0,
                        rotation_radians: 0.0,
                        flip_h: false,
                        flip_v: false,
                        muted: false,
                        fade_in_beats: 0.0,
                        fade_out_beats: 0.0,
                        fade_in_curve: common::model::FadeCurve::Linear,
                        fade_out_curve: common::model::FadeCurve::Linear,
                        ..ImageEvent::default()
                    }],
                }),
            );
            let cl = child.alloc_clip_id();
            child.clips.push(Clip {
                id: cl,
                start_beat: 0.0,
                length_beats: 8.0,
                content_id: cid,
                color: None,
                auto_lipsync: false,
                ..Default::default()
            });
        }
        song.tracks.push(child);
        (song, group_id)
    }

    /// r.md #87: グループの変形オートメーションもレーン行の主導権に従う。
    /// レーン行をランチャーへ渡すと、セルのカーブが `group_transform` を動かす。
    #[test]
    fn グループ変形レーンもランチャーのセルで動く() {
        use common::model::{
            AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
            ClipContent, LaunchSettings, RowPlayback, SessionAutomationClip,
        };
        let (mut song, group_id) = song_with_group(true);
        // Scale X を動かすレーン: アレンジ側は空 (= default 1.0)、セルは 2.0 一定。
        let cell_content = song.alloc_content_id();
        song.clip_contents.insert(
            cell_content,
            ClipContent::Automation(AutomationContent {
                points: vec![AutomationPoint {
                    id: 1,
                    time_beat: 0.0,
                    value: 2.0,
                    curve: AutomationCurve::Linear,
                }],
                next_point_id: 2,
            }),
        );
        let mut lane =
            AutomationLane::new(AutomationTarget::GroupTransform(GroupTransformParam::ScaleX), 1.0);
        lane.id = 1;
        lane.session_clips.push(SessionAutomationClip {
            scene_id: 1,
            clip: AutomationClip {
                id: 1,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cell_content,
                ..AutomationClip::default()
            },
            launch: LaunchSettings::default(),
        });
        lane.launcher = RowPlayback::Launcher { clip_id: 1 };
        let group = song.tracks.iter_mut().find(|t| t.id == group_id).expect("group");
        group.group_transform = Some(ident());
        group.automation_lanes.push(lane);

        let group = song.track_by_id(group_id).expect("group");
        let t = group_active_transform(group, &song, &RowTimeline::preview(9.0), common::mod_plane::ModPlaneRef::default())
            .expect("transform is active");
        assert_eq!(t.scale_x, 2.0, "セルのカーブが効く (拍 9 → 位相 1.0)");

        // 行を止めるとレーン既定値へ戻る (計画書 Q11)。
        let group = song.tracks.iter_mut().find(|t| t.id == group_id).expect("group");
        group.automation_lanes[0].launcher = RowPlayback::LauncherStopped;
        let group = song.track_by_id(group_id).expect("group");
        let t = group_active_transform(group, &song, &RowTimeline::preview(9.0), common::mod_plane::ModPlaneRef::default())
            .expect("transform is active");
        assert_eq!(t.scale_x, 1.0);
    }

    #[test]
    fn audio_only_group_is_excluded() {
        // 視覚 clip を持たない純 audio バスは合成 / overlay の対象外。
        let (song, group_id) = song_with_group(false);
        assert!(is_group_track(&song, group_id));
        assert!(!group_has_visual_content(&song, group_id));
    }

    /// r.md #98: 反転は UV の端を入れ替えるだけ (texture は 1 つのまま)。
    #[test]
    fn flip_uv_swaps_only_the_flipped_axis() {
        // (flip_h, flip_v, uv_min, uv_max)
        let cases = [
            (false, false, (0.0, 0.0), (1.0, 1.0)),
            (true, false, (1.0, 0.0), (0.0, 1.0)),
            (false, true, (0.0, 1.0), (1.0, 0.0)),
            (true, true, (1.0, 1.0), (0.0, 0.0)),
        ];
        for (fh, fv, min, max) in cases {
            assert_eq!(flip_uv(fh, fv), (min, max), "flip_h={fh} flip_v={fv}");
        }
    }

    /// r.md #98: 反転 → 回転の順序。`texture.wgsl` は UV を **回転前の corner** で
    /// `uv_min + corner * (uv_max - uv_min)` と引き、その後 pivot 基準で頂点を回す。
    /// したがって quad に載せるべきは「反転済み UV + 元の rotation + 中心 pivot」で、
    /// 反転のために rotation や pivot を触ってはいけない (触ると 90° 回転 + Flip H が
    /// Resolve / Premiere と違う向きになる)。この契約を quad の構築で固定する。
    #[test]
    fn item_quad_flips_uv_and_keeps_rotation_about_rect_center() {
        let tex = TextureHandle::from_raw(std::num::NonZeroU32::new(7).unwrap());
        let rect = Rect::new(10.0, 20.0, 200.0, 100.0);
        let rot = std::f32::consts::FRAC_PI_2;
        let q = item_quad(rect, tex, 0.5, rot, true, false);
        assert_eq!(q.rect, rect);
        assert_eq!(q.texture, tex);
        assert_eq!(q.alpha, 0.5);
        assert_eq!((q.uv_min, q.uv_max), ((1.0, 0.0), (0.0, 1.0)), "左右反転は UV の x だけ");
        assert_eq!(q.rotation_radians, rot, "回転は反転の影響を受けない");
        assert_eq!(q.rotation_pivot, None, "pivot は rect 中心のまま");
        assert_eq!(q.clip_rect, None);
    }
}
