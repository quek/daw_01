//! 映像の配置をドラッグで直す (`docs/plan_image_overlay.md` §4 P5 / `docs/plan_tachie_group_transform.md` §5.5 /
//! `docs/plan_daw_screen_mv.md` P2)。
//!
//! Video Preview 窓と、本体の画面の配置編集モードが同じものを使う。窓ごとに [`PlacementEditor`] を 1 つ持ち、
//! winit の pointer をそのまま渡す。座標は窓の px、`project_box` はその窓でプロジェクトの縦横比に収めた箱
//! (描画・当たり判定・ドラッグが同じ箱を使う)。確定は `AppEvent` で送る (Undo / lane 録りは handler 側)。

use common::model::{GroupTransform, TextBuiltinParam};
use daw_ui_renderer::{Color, Scene};

use crate::group_compose::CanvasMap;

use crate::app::{AppData, AppEvent, ClipKey};
use crate::app_event_sender::AppEventSender;
use crate::event_video_view::VideoViewEvent;
use crate::launcher_time::RowTimeline;
use crate::video_compositor::{FramePlan, PlanItem};

/// 選択中のクリップ (画像 / 字幕) の枠。`FramePlan` に載り、描画と当たり判定が同じ値を読む。
#[derive(Debug, Clone)]
pub struct SelectionOverlay {
    pub target: ClipKey,
    /// 正規化座標の `(x, y, w, h)`。
    pub rect: (f32, f32, f32, f32),
    pub rotation_radians: f32,
    /// クリップのトラックと、その親グループたちの解決済み Transform (外側から順)。枠を合成画と同じ所へ写す。
    pub transforms: Vec<GroupTransform>,
}

impl SelectionOverlay {
    /// canvas → screen の写像 (Transform を外側から順に合成)。描画・当たり判定・ドラッグで共有する。
    pub fn canvas_map(&self, project_box: (f32, f32, f32, f32)) -> CanvasMap {
        self.transforms.iter().fold(CanvasMap::project(project_box), |m, t| m.child(t))
    }
}

/// 選択中のクリップの枠を組む (`build_frame_plan` が呼ぶ)。出ない字幕 (字幕 device の無いトラックの Text) には
/// 枠を出さない (`text_compose` の表示 gate と一致)。
pub(crate) fn selection_overlay(app: &AppData, rows: &RowTimeline<'_>) -> Option<SelectionOverlay> {
    let target = app.selected_clip_ref()?;
    let song = app.cur.song_doc.song();
    let track = song.track_by_id(target.track_id)?;
    let clip = track.clip_by_id(target.clip_id)?;
    let content = song.clip_contents.get(&clip.content_id)?;
    if content.text().is_some() && !track.has_subtitle_device() {
        return None;
    }
    let (rect, rotation_radians) = pip_geometry(app, target)?;
    let transforms = transform_chain(app, target.track_id, true, rows);
    Some(SelectionOverlay { target, rect, rotation_radians, transforms })
}

/// `track_id` (`include_self` なら自分も) と親グループたちの解決済み Transform を外側から順に。Transform の無い
/// グループは恒等なので飛ばす。親子の循環はトラック数で打ち切る。
fn transform_chain(app: &AppData, track_id: u32, include_self: bool, rows: &RowTimeline<'_>) -> Vec<GroupTransform> {
    let song = app.cur.song_doc.song();
    let mods = app.cur.transport.live.mod_plane.as_ref();
    let mut chain = Vec::new();
    let mut cur = song.track_by_id(track_id);
    if !include_self {
        cur = cur.and_then(|t| t.parent_group_id).and_then(|p| song.track_by_id(p));
    }
    for _ in 0..=song.tracks.len() {
        let Some(t) = cur else { break };
        chain.extend(crate::video_fx::resolve_track_transform(song, t, rows, mods));
        cur = t.parent_group_id.and_then(|p| song.track_by_id(p));
    }
    chain.reverse();
    chain
}

/// 1 つの窓の配置編集の状態 (session-only)。
#[derive(Debug, Default)]
pub struct PlacementEditor {
    /// 窓の中の pointer (px)。窓の外なら `None`。
    cursor: Option<(f32, f32)>,
    clip_drag: Option<ClipDrag>,
    group_drag: Option<GroupDrag>,
    /// ドラッグを始めた文書 (`SongDoc::id_session`)。
    document: u64,
}

impl PlacementEditor {
    pub fn is_dragging(&self) -> bool {
        self.clip_drag.is_some() || self.group_drag.is_some()
    }

    /// pointer の移動。ドラッグ中なら値を送る。`shift` = 角のドラッグで縦横比の扱いを反対にする。
    pub fn pointer_moved(
        &mut self,
        app: &AppData,
        proxy: &AppEventSender,
        cursor: (f32, f32),
        project_box: (f32, f32, f32, f32),
        selection: Option<&SelectionOverlay>,
        shift: bool,
    ) {
        self.cursor = Some(cursor);
        // 掴んだまま別のタブへ移った: 元のタブでは離したことになっている (`AppData::let_go_of_controls`)。
        if self.document != app.cur.song_doc.id_session() {
            (self.clip_drag, self.group_drag) = (None, None);
        }
        if let Some(drag) = self.clip_drag {
            // 描画と同じ **ライブの** group affine で逆写像する (再生中に automation が group を動かしても
            // ハンドルが cursor とずれない)。
            let map = selection.map_or_else(
                || crate::group_compose::CanvasMap::project(project_box),
                |s| s.canvas_map(project_box),
            );
            handle_clip_drag(app, proxy, &drag, cursor, &map, shift);
        }
        if let Some(gdrag) = self.group_drag {
            handle_group_drag(proxy, &gdrag, cursor, app.ui_prefs.aspect_locked != shift);
        }
    }

    pub fn pointer_left(&mut self) {
        self.cursor = None;
    }

    /// 左ボタンの押下。選択中のクリップのハンドル → 選択中トラックの Transform の枠の順に当て、当たれば
    /// ドラッグを始める。どちらにも当たらないときは下にある絵のトラック / クリップを選ぶ。
    /// 何かを始めた / 選んだら `true`。
    pub fn pointer_pressed(
        &mut self,
        app: &AppData,
        proxy: &AppEventSender,
        project_box: (f32, f32, f32, f32),
        plan: &FramePlan,
    ) -> bool {
        let Some(cursor) = self.cursor else {
            return false;
        };
        self.document = app.cur.song_doc.id_session();
        if self.begin_clip_drag(app, proxy, cursor, project_box, plan.selection.as_ref())
            || self.begin_group_drag(app, proxy, cursor, project_box)
        {
            return true;
        }
        match pick_visual(plan, project_box, cursor) {
            Some(Pick::Clip(target)) => {
                let _ = proxy.send_event(AppEvent::SelectClip { target, additive: false });
                true
            }
            Some(Pick::Track(track_id)) => {
                let _ = proxy.send_event(AppEvent::VideoView(VideoViewEvent::SelectTrack(track_id)));
                true
            }
            None => false,
        }
    }

    /// 左ボタンの解放: 進行中のドラッグを終える (begin と同じ種類の End を送る)。
    pub fn pointer_released(&mut self, app: &AppData, proxy: &AppEventSender) {
        if let Some(drag) = self.clip_drag.take() {
            let end_ev = match drag_target_kind(app, drag.target) {
                DragTargetKind::Text => AppEvent::EndTextPiPDrag,
                DragTargetKind::Image => AppEvent::EndImagePiPDrag,
            };
            let _ = proxy.send_event(end_ev);
        }
        if self.group_drag.take().is_some() {
            let _ = proxy.send_event(AppEvent::EndGroupFrameDrag);
        }
    }

    /// 選択中クリップ (画像 / 字幕) のハンドルに当たればドラッグを始める。
    fn begin_clip_drag(
        &mut self,
        app: &AppData,
        proxy: &AppEventSender,
        cursor: (f32, f32),
        project_box: (f32, f32, f32, f32),
        selection: Option<&SelectionOverlay>,
    ) -> bool {
        let Some(sel) = selection else {
            return false;
        };
        let map = sel.canvas_map(project_box);
        let Some(mode) = hit_test_handles(sel.rect, sel.rotation_radians, &map, cursor) else {
            return false;
        };
        // rect 中心 (canvas→screen 写像後) と cursor の角度を保存 (Rotate の差分計算に使う)。
        let (nx, ny, nw, nh) = sel.rect;
        let (cx0, cy0) = map.to_screen(nx + nw * 0.5, ny + nh * 0.5);
        self.clip_drag = Some(ClipDrag {
            mode,
            start_cursor: cursor,
            start_rect: sel.rect,
            start_rotation_radians: sel.rotation_radians,
            start_cursor_angle: (cursor.1 - cy0).atan2(cursor.0 - cx0),
            target: sel.target,
        });
        // drag begin: snapshot 1 個 + lane recording seed。image / text で別の event。
        let begin_ev = match drag_target_kind(app, sel.target) {
            DragTargetKind::Text => AppEvent::BeginTextPiPDrag,
            DragTargetKind::Image => AppEvent::BeginImagePiPDrag,
        };
        let _ = proxy.send_event(begin_ev);
        true
    }

    /// 選択中トラックの Transform の枠に当たればドラッグを始める ([`grab_group`])。
    fn begin_group_drag(
        &mut self,
        app: &AppData,
        proxy: &AppEventSender,
        cursor: (f32, f32),
        project_box: (f32, f32, f32, f32),
    ) -> bool {
        let Some(drag) = grab_group(app, cursor, project_box) else {
            return false;
        };
        let track_id = drag.target_track_id;
        self.group_drag = Some(drag);
        let _ = proxy.send_event(AppEvent::BeginGroupFrameDrag { track_id });
        true
    }
}

/// `cursor` が当たった、選択中トラックの Transform の枠のドラッグ。Transform 配置 device が刺さっていれば対象 (立ち絵 group も
/// 通常トラックも)。枠と同じ値で当てる (枠が出れば必ず、見えている所で掴める)。
fn grab_group(app: &AppData, cursor: (f32, f32), project_box: (f32, f32, f32, f32)) -> Option<GroupDrag> {
    let track_id = app.cursor_track_id()?;
    let scope = app.live_param_scope();
    let rows = app.launcher_timeline(&scope);
    let song = app.cur.song_doc.song();
    let track = song.track_by_id(track_id)?;
    let resolve = |mods| crate::video_fx::resolve_track_transform(song, track, &rows, mods);
    let shown = resolve(app.cur.transport.live.mod_plane.as_ref())?;
    // 親グループの中に居れば、枠は親たちの変形を通った所に出る (合成画と同じ写像)。
    let parent = transform_chain(app, track_id, false, &rows).iter().fold(CanvasMap::project(project_box), |m, t| m.child(t));
    let inner = parent.child(&shown);
    let mode = group_hit_test(&inner, cursor)?;
    let (pivx, pivy) = inner.pivot;
    Some(GroupDrag {
        mode,
        start_cursor: cursor,
        // 変調は動かした値の上に掛かり直すので、起点には入れない (入れると、掴んだ瞬間に変調のぶん跳ぶ)。
        start_transform: resolve(common::mod_plane::ModPlaneRef::default())?,
        target_track_id: track_id,
        parent,
        pivot_screen: (pivx, pivy),
        start_cursor_angle: (cursor.1 - pivy).atan2(cursor.0 - pivx),
        rotation: inner.rotation,
    })
}

/// クリックで選ぶ先。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    /// 画像 / 字幕のクリップ。
    Clip(ClipKey),
    /// 動画、または Transform で配置したトラック (立ち絵 group など)。
    Track(u32),
}

/// `cursor` の下にある一番上の絵。Transform で置いたトラックは丸ごと 1 つ (中の絵に当たっても、枠に当たっても
/// そのトラック) で、その中でも自分の Transform を持つ子 (入れ子のグループ) は子が先に取る。Transform の外の絵は
/// 各アイテムの矩形 (回転込み) で当てる。
fn pick_visual(plan: &FramePlan, project_box: (f32, f32, f32, f32), cursor: (f32, f32)) -> Option<Pick> {
    pick_in(&plan.tracks, &CanvasMap::project(project_box), None, cursor)
}

/// `tracks` (bottom→top、写像 `map` の中) のうち `cursor` の下の一番上。`owner` は囲んでいる Transform のトラック。
fn pick_in(
    tracks: &[crate::video_compositor::PlanTrack],
    map: &CanvasMap,
    owner: Option<u32>,
    cursor: (f32, f32),
) -> Option<Pick> {
    for track in tracks.iter().rev() {
        let (inner, owner) = match track.transform {
            Some(t) => (map.child(&t), Some(track.track_id)),
            None => (*map, owner),
        };
        for item in track.items.iter().rev() {
            let (dest, rotation, pick) = match item {
                PlanItem::Video { dest, .. } => (*dest, 0.0, Pick::Track(track.track_id)),
                // 可視化は Transform で動かす (トラックを選ぶ)。
                PlanItem::Vis { .. } => (crate::visualizer::VIS_DEST, 0.0, Pick::Track(track.track_id)),
                // 抽象図形は透けた全面の絵なので、下のものを選べるように素通しする (トラックの Transform では選べる)。
                PlanItem::Figure { .. } => continue,
                PlanItem::Image { dest, rotation_radians, clip, .. } => (*dest, *rotation_radians, Pick::Clip(*clip)),
                PlanItem::Text(tf) => (
                    (tf.x, tf.y, tf.w, tf.h),
                    tf.rotation_radians,
                    Pick::Clip(ClipKey { track_id: tf.owning_track_id, clip_id: tf.clip_id }),
                ),
                PlanItem::Track(child) => match pick_in(std::slice::from_ref(child.as_ref()), &inner, owner, cursor) {
                    Some(pick) => return Some(pick),
                    None => continue,
                },
            };
            if rect_contains(&inner, dest, rotation, cursor) {
                return Some(owner.map_or(pick, Pick::Track));
            }
        }
        if track.transform.is_some() && matches!(group_hit_test(&inner, cursor), Some(DragMode::Move)) {
            return Some(Pick::Track(track.track_id));
        }
    }
    None
}

/// 正規化 rect (中心回転) が screen の `cursor` を含むか。
fn rect_contains(
    map: &crate::group_compose::CanvasMap,
    (nx, ny, nw, nh): (f32, f32, f32, f32),
    rotation: f32,
    cursor: (f32, f32),
) -> bool {
    let (cx, cy) = map.to_screen(nx + nw * 0.5, ny + nh * 0.5);
    let (sin_r, cos_r) = (map.rotation + rotation).sin_cos();
    let (dx, dy) = (cursor.0 - cx, cursor.1 - cy);
    let lx = dx * cos_r + dy * sin_r;
    let ly = -dx * sin_r + dy * cos_r;
    lx.abs() <= nw * map.size.0 * 0.5 && ly.abs() <= nh * map.size.1 * 0.5
}

/// 選択の枠を描く: Transform 配置の選択中トラックの枠と、選択中クリップの枠。映像の合成の後に
/// screen 座標で描く。
pub(crate) fn draw_selection(
    scene: &mut Scene,
    plan: &FramePlan,
    project_box: (f32, f32, f32, f32),
    daw: &crate::theme::DawColors,
) {
    draw_track_outlines(scene, &plan.tracks, &CanvasMap::project(project_box), daw);
    if let Some(sel) = &plan.selection {
        draw_clip_selection(scene, sel, project_box, daw);
    }
}

/// 選択中の Transform 配置のトラックの枠 (入れ子なら親たちの写像を通す)。
fn draw_track_outlines(
    scene: &mut Scene,
    tracks: &[crate::video_compositor::PlanTrack],
    map: &CanvasMap,
    daw: &crate::theme::DawColors,
) {
    for track in tracks {
        let inner = track.transform.map_or(*map, |t| map.child(&t));
        if track.selected && track.transform.is_some() {
            draw_group_outline(scene, &inner, daw);
        }
        for item in &track.items {
            if let PlanItem::Track(child) = item {
                draw_track_outlines(scene, std::slice::from_ref(child.as_ref()), &inner, daw);
            }
        }
    }
}

/// 配置編集モードの目印: キャンバス (= 書き出される範囲) の外周。
pub(crate) fn draw_canvas_frame(scene: &mut Scene, project_box: (f32, f32, f32, f32), daw: &crate::theme::DawColors) {
    let (x, y, w, h) = project_box;
    let c = daw.video_group_outline;
    let segs = vec![
        daw_ui_renderer::LineSegment { a: [x, y], b: [x + w, y], color: c },
        daw_ui_renderer::LineSegment { a: [x + w, y], b: [x + w, y + h], color: c },
        daw_ui_renderer::LineSegment { a: [x + w, y + h], b: [x, y + h], color: c },
        daw_ui_renderer::LineSegment { a: [x, y + h], b: [x, y], color: c },
    ];
    scene.push_lines(daw_ui_renderer::LineBatch {
        segments: std::sync::Arc::from(segs),
        line_width_px: 3.0,
        clip_rect: None,
    });
}

/// PiP rect を drag 中の状態 (`docs/plan_image_
/// overlay.md` §4 P5)。 cursor delta を normalized 0..=1 に変換して
/// event の x/y/w/h に積む。
#[derive(Debug, Clone, Copy)]
struct ClipDrag {
    mode: DragMode,
    /// drag 開始時の cursor 位置 (窓の px)。
    start_cursor: (f32, f32),
    /// drag 開始時の event rect (normalized 0..=1)。 cursor delta を
    /// この値に加減して新 rect を作る (= 累積誤差なし)。
    start_rect: (f32, f32, f32, f32),
    /// drag 開始時の rotation_radians (radians)。 Rotate mode で
    /// cursor 角度との差分を取って新 rotation を計算する。
    start_rotation_radians: f32,
    /// drag 開始時の「rect 中心から cursor への角度」 (radians)。
    /// Rotate mode で `current_angle - start_cursor_angle + start
    /// _rotation` で新 rotation を出す。
    start_cursor_angle: f32,
    /// 操作中の image clip。 drag 中に selected_clip が切り替えられても
    /// 当初の clip を編集対象として保持。
    target: crate::app::ClipKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    /// rect 全体を平行移動。
    Move,
    /// corner handle を引っ張ってサイズ変更。 corner: 0=NW / 1=NE /
    /// 2=SW / 3=SE。
    Resize { corner: u8 },
    /// 上辺中点から 24 px 外側の rotate handle を引っ張って回転。
    Rotate,
}

/// 立ち絵 group box を drag 中の状態
/// (`docs/plan_tachie_group_transform.md` §5.5)。clip drag (`ClipDrag`)
/// とは別経路: target は track id、編集対象は base `GroupTransform`。
#[derive(Debug, Clone, Copy)]
struct GroupDrag {
    mode: DragMode,
    start_cursor: (f32, f32),
    /// drag 開始時の transform (変調を除く。cursor delta をこれに積む = 累積誤差なし)。
    start_transform: common::model::GroupTransform,
    target_track_id: u32,
    /// 親グループたちの写像 (位置の移動量を親の中身の座標へ戻す)。
    parent: CanvasMap,
    /// drag 開始時の pivot（= anchor）screen 位置。Rotate / Resize の中心。
    pivot_screen: (f32, f32),
    /// Rotate 用: 開始時の pivot→cursor 角度。
    start_cursor_angle: f32,
    /// Resize 用: 画面上の枠の回転 (親の分も含む)。
    rotation: f32,
}

/// Transform で置いたトラックの枠の handle hit-test（任意 pivot 回転に対応）。`m` はその中身の写像
/// ([`CanvasMap::child`]、描画 quad と同じ rect / pivot / rotation) なので overlay 描画と一致する。
fn group_hit_test(m: &CanvasMap, cursor: (f32, f32)) -> Option<DragMode> {
    let ((rx, ry), (rw, rh), rot, (pivx, pivy)) = (m.origin, m.size, m.rotation, m.pivot);
    let (px, py) = (pivx - rx, pivy - ry);
    let (sin_r, cos_r) = rot.sin_cos();
    let rotate = |sx: f32, sy: f32| -> (f32, f32) {
        let lx = sx - pivx;
        let ly = sy - pivy;
        (pivx + lx * cos_r - ly * sin_r, pivy + lx * sin_r + ly * cos_r)
    };
    // rotate handle（上辺中点から 24 px 外側、回転前 y を引いてから回転）と 4 隅を、描画順
    // (`PreviewWindowState::draw_group_overlay` = 回転 → NW → NE → SE → SW) に並べる。
    let handles = [
        (DragMode::Rotate, rotate(rx + rw * 0.5, ry - 24.0), HandleHit::Circle),
        (DragMode::Resize { corner: 0 }, rotate(rx, ry), HandleHit::Square),
        (DragMode::Resize { corner: 1 }, rotate(rx + rw, ry), HandleHit::Square),
        (DragMode::Resize { corner: 3 }, rotate(rx + rw, ry + rh), HandleHit::Square),
        (DragMode::Resize { corner: 2 }, rotate(rx, ry + rh), HandleHit::Square),
    ];
    if let Some(mode) = nearest_handle(cursor, &handles) {
        return Some(mode);
    }
    let (curx, cury) = cursor;
    // body: cursor を pivot 基準で逆回転して unrotated rect に内外判定。
    let lx = (curx - pivx) * cos_r + (cury - pivy) * sin_r;
    let ly = -(curx - pivx) * sin_r + (cury - pivy) * cos_r;
    if lx >= -px && lx <= rw - px && ly >= -py && ly <= rh - py {
        return Some(DragMode::Move);
    }
    None
}

/// 選択枠のハンドルの当たり判定の形 (半径 / 半辺はどちらも [`HANDLE_HIT_R`])。
#[derive(Debug, Clone, Copy)]
enum HandleHit {
    /// 中心からの距離で当てる (回転ハンドル)。
    Circle,
    /// 回転後の中心を囲む軸平行の正方形で当てる (4 隅)。
    Square,
}

/// ハンドルの当たり判定の半径 / 半辺 (px)。描画 (10 px 角) より少し広めで端を掴みやすく。
const HANDLE_HIT_R: f32 = 14.0;

/// **描画順** に並んだ `handles` のうち、当たり判定の中にある近い 1 つ (同じ距離なら後に描いたハンドル、
/// `daw_ui_core::NearestHit`)。枠を小さく縮めると隅どうし / 隅と回転ハンドルの当たりが重なるので、
/// 先に並べたハンドルを常に優先しない。
fn nearest_handle(
    cursor: (f32, f32),
    handles: &[(DragMode, (f32, f32), HandleHit)],
) -> Option<DragMode> {
    let (curx, cury) = cursor;
    handles
        .iter()
        .filter(|&&(_, (hx, hy), shape)| match shape {
            HandleHit::Circle => (curx - hx).hypot(cury - hy) <= HANDLE_HIT_R,
            HandleHit::Square => (curx - hx).abs() <= HANDLE_HIT_R && (cury - hy).abs() <= HANDLE_HIT_R,
        })
        .map(|&(mode, (hx, hy), _)| (mode, (curx - hx).hypot(cury - hy)))
        .collect::<daw_ui_core::NearestHit<_>>()
        .best()
        .map(|(mode, _)| mode)
}

/// group drag delta を base transform に積んで `SetGroupTransformField` を発火。
/// Move=位置(x/y)、Rotate=pivot 周り回転、Resize=pivot 中心の uniform scale。
/// scale の非一様や anchor は inspector の数値で編集する。
fn handle_group_drag(proxy: &AppEventSender, drag: &GroupDrag, cursor: (f32, f32), keep_aspect: bool) {
    use common::model::GroupTransformParam as G;
    let t = drag.start_transform;
    let send = |param: G, value: f32| {
        let _ = proxy.send_event(AppEvent::SetGroupTransformField {
            track_id: drag.target_track_id,
            param,
            value,
        });
    };
    match drag.mode {
        DragMode::Move => {
            let (u0, v0) = drag.parent.from_screen(drag.start_cursor.0, drag.start_cursor.1);
            let (u1, v1) = drag.parent.from_screen(cursor.0, cursor.1);
            let (dx, dy) = (u1 - u0, v1 - v0);
            send(G::X, t.x + dx);
            send(G::Y, t.y + dy);
        }
        DragMode::Rotate => {
            let cur_angle =
                (cursor.1 - drag.pivot_screen.1).atan2(cursor.0 - drag.pivot_screen.0);
            send(
                G::Rotation,
                t.rotation_radians + (cur_angle - drag.start_cursor_angle),
            );
        }
        DragMode::Resize { .. } => {
            let from_pivot = |c: (f32, f32)| (c.0 - drag.pivot_screen.0, c.1 - drag.pivot_screen.1);
            let (from, to) = (from_pivot(drag.start_cursor), from_pivot(cursor));
            let (x, y) = scaled_by_drag((t.scale_x, t.scale_y), from, to, drag.rotation, keep_aspect);
            send(G::ScaleX, x);
            send(G::ScaleY, y);
        }
    }
}

/// Transform の拡大の範囲 (欄と同じ)。
const SCALE_RANGE: (f32, f32) = (0.1, 10.0);

/// 拡大 X / Y を同じ倍率 `ratio` で変える。片方が範囲の端に着いたら両方止まる (比率は崩さない)。
pub(crate) fn scale_uniformly((x, y): (f32, f32), ratio: f32) -> (f32, f32) {
    let (small, large) = (x.min(y).max(f32::EPSILON), x.max(y).max(f32::EPSILON));
    // 最初から範囲の外にあるものを、触っただけで動かさない。
    let ratio = ratio.max((SCALE_RANGE.0 / small).min(1.0)).min((SCALE_RANGE.1 / large).max(1.0));
    (x * ratio, y * ratio)
}

/// 枠の角を pivot から見て `from` から `to` (画面 px) へ引いたときの拡大 X / Y。`keep_aspect` なら pivot からの
/// 距離の比で両方を、そうでなければ `rotation` だけ回った枠の軸ごとに変える。
fn scaled_by_drag(
    (x, y): (f32, f32),
    from: (f32, f32),
    to: (f32, f32),
    rotation: f32,
    keep_aspect: bool,
) -> (f32, f32) {
    // 基準が pivot に近すぎる軸は倍率が決まらないので変えない。
    let ratio = |to: f32, from: f32| if from.abs() > 1.0 { to / from } else { 1.0 };
    if keep_aspect {
        return scale_uniformly((x, y), ratio(to.0.hypot(to.1), from.0.hypot(from.1)));
    }
    let (sin, cos) = rotation.sin_cos();
    let local = |(px, py): (f32, f32)| (px * cos + py * sin, py * cos - px * sin);
    let (from, to) = (local(from), local(to));
    let one = |v: f32, r: f32| (v * r).clamp(SCALE_RANGE.0, SCALE_RANGE.1);
    (one(x, ratio(to.0, from.0)), one(y, ratio(to.1, from.1)))
}

/// `docs/plan_image_overlay.md` §4 P5: 5 個の handle (NW/NE/SW/SE +
/// 中央) と PiP rect 内部に対し hit-test を行い、 drag mode を返す。
/// rect 外 / handle 外なら `None`。 corner handle の hit-box 半径は
/// 描画サイズ (10 px) より少し広めの 14 px (= 端を掴みやすく)。
fn hit_test_handles(
    overlay: (f32, f32, f32, f32),
    child_rotation_radians: f32,
    map: &crate::group_compose::CanvasMap,
    cursor: (f32, f32),
) -> Option<DragMode> {
    let (nx, ny, nw, nh) = overlay;
    // 子 PiP を canvas→screen 写像（通常 image は project_box 恒等、active
    // group の子は親 group の affine）。描画 (`draw_selection_overlay`) と
    // 同じ `CanvasMap` を使うので hit box が縁取り・ハンドルと完全一致する。
    let (cx0, cy0) = map.to_screen(nx + nw * 0.5, ny + nh * 0.5);
    let rw = nw * map.size.0;
    let rh = nh * map.size.1;
    // 総回転 = group 軸回転 + 子自身の回転。
    let (sin_r, cos_r) = (map.rotation + child_rotation_radians).sin_cos();
    let rotate_point = |lx: f32, ly: f32| -> (f32, f32) {
        (cx0 + lx * cos_r - ly * sin_r, cy0 + lx * sin_r + ly * cos_r)
    };
    let half_w = rw * 0.5;
    let half_h = rh * 0.5;
    let (curx, cury) = cursor;
    // 4 corner handles (回転後座標) と Rotate handle (上辺中点から 24 px 外側) を、描画順
    // (`PreviewWindowState::draw_selection_overlay` = NW → NE → SW → SE → 中央 → 回転) に並べる。
    let handles = [
        (DragMode::Resize { corner: 0 }, rotate_point(-half_w, -half_h), HandleHit::Square), // NW
        (DragMode::Resize { corner: 1 }, rotate_point(half_w, -half_h), HandleHit::Square), // NE
        (DragMode::Resize { corner: 2 }, rotate_point(-half_w, half_h), HandleHit::Square), // SW
        (DragMode::Resize { corner: 3 }, rotate_point(half_w, half_h), HandleHit::Square), // SE
        (DragMode::Rotate, rotate_point(0.0, -half_h - 24.0), HandleHit::Circle),
    ];
    if let Some(mode) = nearest_handle(cursor, &handles) {
        return Some(mode);
    }
    // 内部 rect (= move handle)。 rotation を逆変換して cursor を rect
    // local 系に持ち込み、 axis-aligned 内外判定する。
    let lx = (curx - cx0) * cos_r + (cury - cy0) * sin_r;
    let ly = -(curx - cx0) * sin_r + (cury - cy0) * cos_r;
    if lx.abs() <= half_w && ly.abs() <= half_h {
        return Some(DragMode::Move);
    }
    None
}

/// 配置編集と幅 / 高さの欄で縮められる下限 (キャンバスの 1%、視認可能性)。
const MIN_SIDE: f32 = 0.01;

/// 縦横比を保って縮めるときの倍率の下限: 短い方の辺が [`MIN_SIDE`]。最初からそれより細いものは今の大きさ
/// (下限のせいで大きくなることはない)。
pub(crate) fn min_scale(w: f32, h: f32) -> f32 {
    (MIN_SIDE / w.min(h)).min(1.0)
}

/// `rotation` だけ回した rect の角 `corner` を、キャンバス上で `(dx, dy)` 引っ張った rect ([`resize_rect`] の回転対応)。
/// `canvas` = キャンバスの画面上の大きさ (px、回転は px の空間で起きる)。画面上で対角の隅が動かない。
fn resize_rotated_rect(
    start: (f32, f32, f32, f32),
    rotation: f32,
    corner: u8,
    (dx, dy): (f32, f32),
    canvas: (f32, f32),
    keep_aspect: bool,
) -> (f32, f32, f32, f32) {
    let keep = keep_aspect.then_some(canvas);
    if rotation == 0.0 {
        return resize_rect(start, corner, (dx, dy), keep, true);
    }
    let (sin, cos) = rotation.sin_cos();
    let (px, py) = (dx * canvas.0, dy * canvas.1);
    let local = ((px * cos + py * sin) / canvas.0, (py * cos - px * sin) / canvas.1);
    let (x, y, w, h) = resize_rect(start, corner, local, keep, false);
    // 絵は中心のまわりに回るので、中心の移動も絵の軸に沿わせる (px で回して戻す)。
    let (sx, sy, sw, sh) = start;
    let (mx, my) = ((x + w * 0.5 - sx - sw * 0.5) * canvas.0, (y + h * 0.5 - sy - sh * 0.5) * canvas.1);
    let cx = sx + sw * 0.5 + (mx * cos - my * sin) / canvas.0;
    let cy = sy + sh * 0.5 + (mx * sin + my * cos) / canvas.1;
    (cx - w * 0.5, cy - h * 0.5, w, h)
}

/// 角 `corner` を正規化座標で `(dx, dy)` 引っ張った rect。対角の隅は動かない。`fit` = 画面 (0..=1) からはみ出させない
/// (回した絵は枠の軸が画面の端と揃わないので、大きさだけ画面までにする)。
/// `keep_aspect` = 縦横比を保つ。中身はキャンバスの画面上の大きさ (px) で、pointer を元の対角線へ見た目どおりに
/// 射影するのに使う。
fn resize_rect(
    (x, y, w, h): (f32, f32, f32, f32),
    corner: u8,
    (dx, dy): (f32, f32),
    keep_aspect: Option<(f32, f32)>,
    fit: bool,
) -> (f32, f32, f32, f32) {
    // 0=NW / 1=NE / 2=SW / 3=SE。
    let (left, top) = (corner.is_multiple_of(2), corner < 2);
    let (max_w, max_h) = if fit {
        (if left { x + w } else { 1.0 - x }, if top { y + h } else { 1.0 - y })
    } else {
        (1.0, 1.0)
    };
    let (dw, dh) = (if left { -dx } else { dx }, if top { -dy } else { dy });
    let (nw, nh) = match keep_aspect {
        Some((cw, ch)) if w > 0.0 && h > 0.0 => {
            let (a, b) = ((w * cw).powi(2), (h * ch).powi(2));
            let scale = 1.0 + (dw / w * a + dh / h * b) / (a + b).max(f32::EPSILON);
            let scale = scale.max(min_scale(w, h)).min((max_w / w).min(max_h / h));
            (w * scale, h * scale)
        }
        _ => ((w + dw).min(max_w).max(MIN_SIDE.min(w)), (h + dh).min(max_h).max(MIN_SIDE.min(h))),
    };
    (if left { x + w - nw } else { x }, if top { y + h - nh } else { y }, nw, nh)
}

/// drag delta を `start_rect` (normalized 0..=1) に積んで AppEvent::
/// SetClipImage{X/Y/W/H} を発火する。 lane 経由の override は handler
/// 側で「ImageEvent.field を直接書く」 動作で、 lane があれば lane
/// が override し続ける (= drag の見た目変化は lane を無効化しない限り
/// 隠れる)。 P5.3 段階では「lane があれば現在 playhead に point を
/// 打つ」 までは実装しないので、 lane がある field は drag が無視される
/// 形になる (P5 完了後のフォロー)。
fn handle_clip_drag(
    app: &AppData,
    proxy: &AppEventSender,
    drag: &ClipDrag,
    cursor: (f32, f32),
    map: &crate::group_compose::CanvasMap,
    shift: bool,
) {
    // cursor の screen delta を canvas-norm の子 PiP delta に逆写像する。
    // 通常 image は project_box 恒等写像（従来どおり）、active group の子は
    // 親 group の affine（回転 + 非一様 scale）を除去する。2 点の `from_screen`
    // の差を取るので pivot まわりの平行移動は相殺され、delta だけが残る。
    let (cu, cv) = map.from_screen(cursor.0, cursor.1);
    let (su, sv) = map.from_screen(drag.start_cursor.0, drag.start_cursor.1);
    let dx = cu - su;
    let dy = cv - sv;
    let (sx0, sy0, sw0, sh0) = drag.start_rect;
    let (nx, ny, nw, nh) = match drag.mode {
        DragMode::Move => {
            // rect 全体を平行移動。 rect が画面外に出ないよう x/y を
            // [0, 1-w] / [0, 1-h] で clamp。 w/h は不変。
            let new_x = (sx0 + dx).clamp(0.0, (1.0 - sw0).max(0.0));
            let new_y = (sy0 + dy).clamp(0.0, (1.0 - sh0).max(0.0));
            (new_x, new_y, sw0, sh0)
        }
        DragMode::Resize { corner } => {
            // 画像は「縦横比 固定」に従い (Shift で反対)、字幕の枠は自由 (Shift で保つ)。
            let keep = match drag_target_kind(app, drag.target) {
                DragTargetKind::Image => app.ui_prefs.aspect_locked != shift,
                DragTargetKind::Text => shift,
            };
            resize_rotated_rect(drag.start_rect, drag.start_rotation_radians, corner, (dx, dy), map.size, keep)
        }
        DragMode::Rotate => {
            // Rotate mode: cursor の rect 中心からの角度差分で子の rotation を
            // 更新。rect 中心は `CanvasMap` で写像（group 空間なら group affine
            // 適用後の中心）。group_rot は drag 中一定なので角度差分はそのまま
            // 子 rotation の差分になる。
            let (nx0, ny0, nw0, nh0) = drag.start_rect;
            let (cx0, cy0) = map.to_screen(nx0 + nw0 * 0.5, ny0 + nh0 * 0.5);
            let cur_angle = (cursor.1 - cy0).atan2(cursor.0 - cx0);
            let new_rotation = drag.start_rotation_radians
                + (cur_angle - drag.start_cursor_angle);
            // 値が変わったときだけ発火 (= 0.001 rad ≒ 0.057° 未満は skip)。
            // Move/Resize と同じく **model の現値** と比較する (drag 開始値と
            // 比較すると静止カーソルでも同値イベントを再発火し続ける)。
            let kind = drag_target_kind(app, drag.target);
            let cur_rot =
                pip_geometry(app, drag.target).map_or(drag.start_rotation_radians, |(_, rot)| rot);
            if (new_rotation - cur_rot).abs() > 1e-3 {
                let (target, value) = (drag.target, new_rotation);
                let ev = match kind {
                    DragTargetKind::Text => AppEvent::SetClipTextParam { target, param: TextBuiltinParam::Rotation, value },
                    DragTargetKind::Image => AppEvent::SetClipImageRotation { target, value },
                };
                let _ = proxy.send_event(ev);
            }
            return;
        }
    };
    // 値が変わった field だけ AppEvent を発火 (= 無駄な undo step を
    // 発生させない)。 比べる現値は確定先と同じ片から読む ([`pip_geometry`])。
    let target = drag.target;
    let kind = drag_target_kind(app, target);
    let Some(((cx, cy, cw, ch), _)) = pip_geometry(app, target) else {
        return;
    };
    let set = |now: f32, value: f32, param: TextBuiltinParam, image: fn(ClipKey, f32) -> AppEvent| {
        if (value - now).abs() <= 1e-5 {
            return;
        }
        let _ = proxy.send_event(match kind {
            DragTargetKind::Text => AppEvent::SetClipTextParam { target, param, value },
            DragTargetKind::Image => image(target, value),
        });
    };
    set(cx, nx, TextBuiltinParam::X, |target, value| AppEvent::SetClipImageX { target, value });
    set(cy, ny, TextBuiltinParam::Y, |target, value| AppEvent::SetClipImageY { target, value });
    set(cw, nw, TextBuiltinParam::W, |target, value| AppEvent::SetClipImageW { target, value });
    set(ch, nh, TextBuiltinParam::H, |target, value| AppEvent::SetClipImageH { target, value });
}

/// docs/plan_text_overlay.md §4 P6: drag target の clip kind
/// (image / text)。 `BeginImagePiPDrag` vs `BeginTextPiPDrag` 等、 同
/// idiom の event を分岐するのに使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragTargetKind {
    Image,
    Text,
}

/// PiP 枠が映す clip `target` の rect `(x, y, w, h)` と回転。 画像は drag が確定する
/// `SetClipImage*` と Inspector の値と同じく、**編集が効く片** (窓に見えている最初の
/// ひと続き、`handler::clip_window`) から読む — content の先頭 event を読むと、分割の片のクリップで
/// 枠と drag の起点が別の片の値になる。 image / text clip でない / 見えている画像が無ければ `None`。
fn pip_geometry(app: &AppData, target: ClipKey) -> Option<((f32, f32, f32, f32), f32)> {
    app.image_first_event(target, |e| ((e.x, e.y, e.w, e.h), e.rotation_radians))
        .or_else(|| app.clip_text(target).map(|t| ((t.x, t.y, t.w, t.h), t.rotation_radians)))
}

fn drag_target_kind(app: &AppData, target: ClipKey) -> DragTargetKind {
    let content = app
        .cur.song_doc.song()
        .track_by_id(target.track_id)
        .and_then(|t| t.clip_by_id(target.clip_id))
        .and_then(|c| app.cur.song_doc.song().clip_contents.get(&c.content_id));
    match content {
        Some(common::model::ClipContent::Text(_)) => DragTargetKind::Text,
        _ => DragTargetKind::Image,
    }
}


/// 選択中 group / Transform の bounding box + anchor 十字 + rotate/scale ハンドルを
/// 描く。描画 quad と同一の [`group_quad_params`](crate::group_compose::group_quad_params)
/// を使うので位置は完全一致（近似なし）。
pub(crate) fn draw_group_outline(scene: &mut Scene, m: &CanvasMap, daw: &crate::theme::DawColors) {
    let ((rx, ry), (rw, rh), rot, (pivx, pivy)) = (m.origin, m.size, m.rotation, m.pivot);
    let (sin_r, cos_r) = rot.sin_cos();
    let rotate_pt = |sx: f32, sy: f32| -> [f32; 2] {
        let lx = sx - pivx;
        let ly = sy - pivy;
        [pivx + lx * cos_r - ly * sin_r, pivy + lx * sin_r + ly * cos_r]
    };
    let c0 = rotate_pt(rx, ry);
    let c1 = rotate_pt(rx + rw, ry);
    let c2 = rotate_pt(rx + rw, ry + rh);
    let c3 = rotate_pt(rx, ry + rh);
    // 親グループの範囲枠。暗い映像面の上に置く極性固定トークン (r.md #48)。
    let stroke = daw.video_group_outline;
    let edges = vec![
        daw_ui_renderer::LineSegment { a: c0, b: c1, color: stroke },
        daw_ui_renderer::LineSegment { a: c1, b: c2, color: stroke },
        daw_ui_renderer::LineSegment { a: c2, b: c3, color: stroke },
        daw_ui_renderer::LineSegment { a: c3, b: c0, color: stroke },
    ];
    scene.push_lines(daw_ui_renderer::LineBatch {
        segments: std::sync::Arc::from(edges),
        line_width_px: 2.0,
        clip_rect: None,
    });
    // anchor marker: pivot（= 回転・スケール中心）に小さな十字。
    const AH: f32 = 7.0;
    let cross = vec![
        daw_ui_renderer::LineSegment { a: [pivx - AH, pivy], b: [pivx + AH, pivy], color: stroke },
        daw_ui_renderer::LineSegment { a: [pivx, pivy - AH], b: [pivx, pivy + AH], color: stroke },
    ];
    scene.push_lines(daw_ui_renderer::LineBatch {
        segments: std::sync::Arc::from(cross),
        line_width_px: 2.0,
        clip_rect: None,
    });
    // rotate handle: 上辺中点から外側 24px（runner の group_hit_test の Rotate 判定位置と一致）。
    let top_mid = rotate_pt(rx + rw * 0.5, ry);
    let rot_knob = rotate_pt(rx + rw * 0.5, ry - 24.0);
    scene.push_lines(daw_ui_renderer::LineBatch {
        segments: std::sync::Arc::from(vec![daw_ui_renderer::LineSegment {
            a: top_mid,
            b: rot_knob,
            color: stroke,
        }]),
        line_width_px: 2.0,
        clip_rect: None,
    });
    // handle ノブ（rotate + 4 corner scale）を小四角で描画（box 角 = Resize 判定位置）。
    const KNOB: f32 = 9.0;
    for [hx, hy] in [rot_knob, c0, c1, c2, c3] {
        scene.push_rect(daw_ui_renderer::RectCommand {
            rect: daw_ui_renderer::Rect::new(hx - KNOB * 0.5, hy - KNOB * 0.5, KNOB, KNOB),
            fill: stroke,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [2.0; 4],
            clip_rect: None,
        });
    }
}

/// `selection_overlay` を screen px に変換し、 縁取り + 4 corner +
/// center + rotate handle を scene に push する。 `selection
/// _overlay` が `None` ならただ早期 return。 縁取りは rect 中心
/// 旋回で `selection_rotation_radians` を反映 (= 画像と一緒に回る)。
/// 4 corner handle / center handle / rotate handle 位置も同様に
/// 回転後座標で描画 (`docs/plan_image_automation.md` rotation)。
pub(crate) fn draw_clip_selection(
    scene: &mut Scene,
    sel: &SelectionOverlay,
    project_box: (f32, f32, f32, f32),
    daw: &crate::theme::DawColors,
) {
    let (nx, ny, nw, nh) = sel.rect;
    // PiP rect は project_resolution の letterbox 内座標系 (画像
    // 描画と同 idiom)。 window resize しても画像と縁取りが一致する。
    // 選択中 clip が active visual group の子なら group 空間へ写像する
    // （= 縁取り / ハンドルが親 group の移動・回転・スケールに追従）。
    // group の子でなければ恒等写像（canvas == project_box）で従来どおり。
    let map = sel.canvas_map(project_box);
    // rect 中心 = 子 PiP 中心を canvas→screen 写像。half 寸法は canvas 軸上の
    // 長さ（group の非一様 scale を含む）。総回転 = group 軸回転 + 子自身の
    // 回転。child rotation = 0 + group なら厳密に回転長方形（shear なし）。
    let (cx, cy) = map.to_screen(nx + nw * 0.5, ny + nh * 0.5);
    let rw = nw * map.size.0;
    let rh = nh * map.size.1;
    let rot = map.rotation + sel.rotation_radians;
    let (sin_r, cos_r) = rot.sin_cos();
    // (cx 基準の local x, y) → screen の (px, py)。
    let rotate = |lx: f32, ly: f32| -> (f32, f32) {
        (cx + lx * cos_r - ly * sin_r, cy + lx * sin_r + ly * cos_r)
    };
    let half_w = rw * 0.5;
    let half_h = rh * 0.5;
    // 4 corner (回転前 local → 回転後 screen)。
    let nw_p = rotate(-half_w, -half_h);
    let ne_p = rotate(half_w, -half_h);
    let se_p = rotate(half_w, half_h);
    let sw_p = rotate(-half_w, half_h);
    // 縁取り 4 edge を line で描画。 push_lines は 1 batch で
    // 複数 segment OK。 LineSegment の field は `a: [f32; 2]` /
    // `b: [f32; 2]` / `color`。
    // 選択枠。暗い映像面の上の極性固定トークン (r.md #48)。
    let stroke_color = daw.video_selection_stroke;
    const STROKE_W: f32 = 2.0;
    let edge_pts: Vec<daw_ui_renderer::LineSegment> = vec![
        daw_ui_renderer::LineSegment {
            a: [nw_p.0, nw_p.1],
            b: [ne_p.0, ne_p.1],
            color: stroke_color,
        },
        daw_ui_renderer::LineSegment {
            a: [ne_p.0, ne_p.1],
            b: [se_p.0, se_p.1],
            color: stroke_color,
        },
        daw_ui_renderer::LineSegment {
            a: [se_p.0, se_p.1],
            b: [sw_p.0, sw_p.1],
            color: stroke_color,
        },
        daw_ui_renderer::LineSegment {
            a: [sw_p.0, sw_p.1],
            b: [nw_p.0, nw_p.1],
            color: stroke_color,
        },
    ];
    scene.push_lines(daw_ui_renderer::LineBatch {
        segments: std::sync::Arc::from(edge_pts),
        line_width_px: STROKE_W,
        clip_rect: None,
    });
    // rotate handle: 上辺中点から外側 24 px (= 回転前 (0, -half_h
    // - 24))。 line で center と繋ぐ。
    const ROTATE_OFFSET: f32 = 24.0;
    let rotate_p = rotate(0.0, -half_h - ROTATE_OFFSET);
    let top_mid = rotate(0.0, -half_h);
    let rot_line = daw_ui_renderer::LineBatch {
        segments: std::sync::Arc::from(vec![daw_ui_renderer::LineSegment {
            a: [top_mid.0, top_mid.1],
            b: [rotate_p.0, rotate_p.1],
            color: stroke_color,
        }]),
        line_width_px: STROKE_W,
        clip_rect: None,
    };
    scene.push_lines(rot_line);
    // Corner / center / rotate handle (= 6 個)。 handle 自体は
    // axis-aligned rect で描画 (= 回転後の中心位置に小 square)。
    const HANDLE: f32 = 10.0;
    // 選択ハンドルと、その縁取り (映像の上で必ず立つ純黒)。両テーマ同値の極性固定トークン。
    let handle_color = daw.video_handle;
    let handle_border = daw.video_handle_border;
    let handle_centers = [
        nw_p,
        ne_p,
        sw_p,
        se_p,
        (cx, cy),
        rotate_p,
    ];
    for (hx, hy) in handle_centers {
        scene.push_rect(daw_ui_renderer::RectCommand {
            rect: daw_ui_renderer::Rect::new(
                hx - HANDLE * 0.5,
                hy - HANDLE * 0.5,
                HANDLE,
                HANDLE,
            ),
            fill: handle_color,
            border: handle_border,
            border_width: 1.0,
            radius: [2.0; 4],
            clip_rect: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 20px 角まで縮めた PiP では 4 隅のハンドルの当たり箱 (±14px) が重なる。重なりを押すと **近い隅** を掴む
    /// (先に判定した NW ではない)。rect は screen (500, 500)〜(520, 520)。
    #[test]
    fn overlapping_image_handles_grab_the_nearest_corner() {
        let map = crate::group_compose::CanvasMap::project((0.0, 0.0, 1000.0, 1000.0));
        let overlay = (0.5, 0.5, 0.02, 0.02);
        for (cursor, corner) in [((512.0, 512.0), 3), ((508.0, 512.0), 2), ((512.0, 508.0), 1), ((508.0, 508.0), 0)] {
            let mode = hit_test_handles(overlay, 0.0, &map, cursor);
            assert!(
                matches!(mode, Some(DragMode::Resize { corner: c }) if c == corner),
                "{cursor:?}: 近い隅 {corner} を掴む (got {mode:?})"
            );
        }
    }

    /// 縦横比を保つと、どの角でも対角の隅が動かず比率が変わらない。画面の端で止まるときも比率のまま。
    #[test]
    fn resizing_with_the_aspect_kept_pins_the_opposite_corner() {
        let start = (0.4, 0.4, 0.2, 0.1);
        let canvas = Some((1920.0, 1080.0));
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        for (corner, sx, sy) in [(0, -1.0, -1.0), (1, 1.0, -1.0), (2, -1.0, 1.0), (3, 1.0, 1.0)] {
            // 対角線に沿って 1.5 倍 / 横だけ / 端を越える大きさ。
            for (dx, dy) in [(0.1, 0.05), (0.1, 0.0), (5.0, 5.0), (-5.0, -5.0)] {
                let (x, y, w, h) = resize_rect(start, corner, (dx * sx, dy * sy), canvas, true);
                assert!(near(w / h, 2.0), "corner {corner}: {w} x {h}");
                let pinned = |c: u8, r: (f32, f32, f32, f32)| (if c.is_multiple_of(2) { r.0 + r.2 } else { r.0 }, if c < 2 { r.1 + r.3 } else { r.1 });
                let (a, b) = (pinned(corner, start), pinned(corner, (x, y, w, h)));
                assert!(near(a.0, b.0) && near(a.1, b.1), "corner {corner}: {a:?} -> {b:?}");
                assert!(x >= -1e-6 && y >= -1e-6 && x + w <= 1.0 + 1e-6 && y + h <= 1.0 + 1e-6);
            }
        }
        let (_, _, w, h) = resize_rect(start, 3, (0.1, 0.05), canvas, true);
        assert!(near(w, 0.3) && near(h, 0.15), "対角線に沿えば pointer に付いてくる");
        assert_eq!(resize_rect(start, 3, (0.1, 0.0), None, true).3, 0.1, "保たないときは横だけ変わる");
        // 最初から下限より細い画像を縮めようとして、大きくならない。
        let (_, _, w, h) = resize_rect((0.0, 0.5, 1.0, 0.0046), 3, (-0.5, 0.0), canvas, true);
        assert!(near(w, 1.0) && near(h, 0.0046), "{w} x {h}");
    }

    /// 回した絵の角も、画面で見えている向きに付いてくる: 掴んだ角は pointer の所へ、対角の隅は動かない。
    #[test]
    fn a_rotated_corner_follows_the_pointer() {
        let map = CanvasMap::project((0.0, 0.0, 1600.0, 900.0));
        let start = (0.4, 0.4, 0.2, 0.2);
        // 画面上の隅 (描画と同じ: 中心のまわりに px で回す)。
        let corner_at = |(x, y, w, h): (f32, f32, f32, f32), rot: f32, c: u8| {
            let (cx, cy) = map.to_screen(x + w * 0.5, y + h * 0.5);
            let lx = w * 800.0 * if c.is_multiple_of(2) { -1.0 } else { 1.0 };
            let ly = h * 450.0 * if c < 2 { -1.0 } else { 1.0 };
            (cx + lx * rot.cos() - ly * rot.sin(), cy + lx * rot.sin() + ly * rot.cos())
        };
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01;
        for rot in [std::f32::consts::FRAC_PI_2, std::f32::consts::PI, 0.7] {
            for c in 0..4 {
                let (from, pin) = (corner_at(start, rot, c), corner_at(start, rot, 3 - c));
                // 対角線に沿って 1.25 倍になる所まで引く。
                let to = (from.0 + (from.0 - pin.0) * 0.25, from.1 + (from.1 - pin.1) * 0.25);
                let delta = ((to.0 - from.0) / 1600.0, (to.1 - from.1) / 900.0);
                for keep in [true, false] {
                    let r = resize_rotated_rect(start, rot, c, delta, map.size, keep);
                    assert!(near(corner_at(r, rot, c), to), "rot {rot} corner {c} keep {keep}: {r:?}");
                    assert!(near(corner_at(r, rot, 3 - c), pin), "rot {rot} corner {c} keep {keep}: {r:?}");
                }
            }
        }
    }

    /// Transform の枠: 比率を保つなら両方が同じ倍率で範囲の端でも崩れず、保たないなら回した枠の軸ごとに変わる。
    #[test]
    fn transform_corner_keeps_or_frees_the_aspect() {
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4;
        let start = (1.0, 2.0);
        assert!(near(scaled_by_drag(start, (100.0, 50.0), (200.0, 100.0), 0.0, true), (2.0, 4.0)));
        assert!(near(scaled_by_drag(start, (100.0, 50.0), (9000.0, 4500.0), 0.0, true), (5.0, 10.0)), "端でも 1:2");
        assert!(near(scaled_by_drag(start, (100.0, 50.0), (200.0, 50.0), 0.0, false), (2.0, 2.0)), "横だけ");
        // 90° 回した枠では、画面の縦が枠の横。
        let quarter = std::f32::consts::FRAC_PI_2;
        assert!(near(scaled_by_drag(start, (-50.0, 100.0), (-50.0, 200.0), quarter, false), (2.0, 2.0)));
        assert!(near(scale_uniformly((20.0, 1.0), 1.0), (20.0, 1.0)), "範囲の外でも触っただけでは動かない");
    }

    /// group の枠でも同じ: 回転ハンドル (上辺中点の 24px 上) と NW 隅の当たりが重なる所では近い方を掴む。
    /// group rect は (500, 500)〜(520, 520)、回転ハンドルは (510, 476)。
    #[test]
    fn overlapping_group_handles_grab_the_nearest_one() {
        let transform = common::model::GroupTransform {
            x: 0.0,
            y: 0.0,
            scale_x: 0.02,
            scale_y: 0.02,
            anchor_x: 0.0,
            anchor_y: 0.0,
            rotation_radians: 0.0,
            ..common::model::GroupTransform::default()
        };
        let m = CanvasMap::project((500.0, 500.0, 1000.0, 1000.0)).child(&transform);
        // NW 隅に 12.1px / 回転ハンドルに 13.9px。
        let mode = group_hit_test(&m, (505.0, 489.0));
        assert!(matches!(mode, Some(DragMode::Resize { .. })), "近い NW 隅を掴む (got {mode:?})");
        // 回転ハンドルに 11.7px / NW 隅に 14.3px。
        let mode = group_hit_test(&m, (506.0, 487.0));
        assert!(matches!(mode, Some(DragMode::Rotate)), "近い回転ハンドルを掴む (got {mode:?})");
    }

    /// 1000 x 1000 px の画面に、小さい枠 (150 px 角) を置いたトラック。左右の位置にはレーンがあり、変調も掛かっている。
    struct FramedTrack {
        app: AppData,
        editor: PlacementEditor,
        events: (AppEventSender, crate::app_event_sender::AppEventReceiver),
        track_id: u32,
    }

    impl FramedTrack {
        const SCREEN: (f32, f32, f32, f32) = (0.0, 0.0, 1000.0, 1000.0);

        /// `modulated` = 変調で右へずれる量 (画面の幅に対する割合)。
        fn new(modulated: f32) -> Self {
            use common::model::{
                AutomationLane, AutomationTarget, Device, GroupTransformParam, ModRouting, PluginInstance, Polarity,
            };
            let mut app = crate::test_support::headless_app();
            let track_id = app.cur.song_doc.song().tracks[0].id;
            let x = AutomationTarget::GroupTransform(GroupTransformParam::X);
            app.select_track(track_id);
            app.handle_event(AppEvent::AddModSource { kind: crate::app::ModSourceKindTag::Lfo });
            let source_id = app.cur.song_doc.song().mod_sources[0].id;
            app.edit_song(|song| {
                let transform = PluginInstance::new(
                    common::video_fx::TRANSFORM_ID.into(),
                    common::plugin_format::PluginFormat::Builtin,
                );
                song.tracks[0].devices.insert(0, Device::Plugin(transform));
                song.tracks[0].group_transform =
                    Some(GroupTransform { scale_x: 0.15, scale_y: 0.15, ..GroupTransform::default() });
                song.push_lane(track_id, AutomationLane::new(x.clone(), 0.0));
                song.tracks[0].mod_routings.push(ModRouting {
                    id: 1,
                    target: x,
                    source_id,
                    // X の範囲は -1..1 なので、深さ 1 で 2 動く。
                    depth: modulated / 2.0,
                    polarity: Polarity::Unipolar,
                    enabled: true,
                });
            });
            app.cur.transport.live.mod_plane.push(source_id, 1.0);
            Self { app, editor: PlacementEditor::default(), events: crate::test_support::event_channel(), track_id }
        }

        fn deliver(&mut self) {
            while let Some(event) = self.events.1.try_recv() {
                self.app.handle_event(event);
            }
        }

        fn moved(&mut self, cursor: (f32, f32)) {
            self.editor.pointer_moved(&self.app, &self.events.0, cursor, Self::SCREEN, None, false);
            self.deliver();
        }

        fn pressed(&mut self) -> bool {
            self.editor.pointer_pressed(&self.app, &self.events.0, Self::SCREEN, &FramePlan::default());
            self.deliver();
            self.editor.is_dragging()
        }

        fn released(&mut self) {
            self.editor.pointer_released(&self.app, &self.events.0);
            self.deliver();
        }

        /// 枠の中心 (画面 px)。
        fn frame(&self) -> (f32, f32) {
            let scope = self.app.live_param_scope();
            let rows = self.app.launcher_timeline(&scope);
            let chain = transform_chain(&self.app, self.track_id, true, &rows);
            let map = chain.iter().fold(CanvasMap::project(Self::SCREEN), |m, t| m.child(t));
            map.to_screen(0.5, 0.5)
        }

        fn tick(&mut self, beat: f64) {
            self.app.cur.transport.playhead_beat = Some(beat);
            self.app.record_automation_tick(beat);
        }
    }

    /// 枠は見えている所で掴め、掴んだ所が指に付いてくる: 変調でずれている枠も、録っている最中 (Latch は離した後も続く) の枠も。
    #[test]
    fn a_frame_is_grabbed_where_it_is_shown() {
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01;
        for modulated in [0.0, 0.3] {
            for recording in [false, true] {
                let case = format!("変調 {modulated} / 録音 {recording}");
                let mut f = FramedTrack::new(modulated);
                f.app.cur.recording.recording_mode = common::model::RecordingMode::Latch;
                f.app.cur.transport.is_playing = recording;
                let mut beat = 1.0;
                let mut run = |f: &mut FramedTrack| {
                    beat += if recording { 1.0 / 15.0 } else { 0.0 };
                    f.tick(beat);
                };
                run(&mut f);
                let mut want = (500.0 + modulated * 1000.0, 500.0);
                // 2 回目は、1 回目に動かした先で掴む。
                for by in [(250.0_f32, 100.0_f32), (-100.0, -300.0)] {
                    assert!(near(f.frame(), want), "{case}: 枠は {:?}", f.frame());
                    f.moved(want);
                    assert!(f.pressed(), "{case}: 枠の中心で掴めない");
                    for step in 0..=10_u8 {
                        let part = f32::from(step) / 10.0;
                        let to = (want.0 + by.0 * part, want.1 + by.1 * part);
                        f.moved(to);
                        run(&mut f);
                        assert!(near(f.frame(), to), "{case}: 指は {to:?}、枠は {:?}", f.frame());
                    }
                    f.released();
                    want = (want.0 + by.0, want.1 + by.1);
                    for _ in 0..15 {
                        run(&mut f);
                    }
                }
            }
        }
    }

    /// 掴んだまま別のタブへ移ったら、そのドラッグは終わる (移った先のタブの、同じ番号のトラックを動かさない)。
    #[test]
    fn a_drag_does_not_follow_into_another_tab() {
        let mut f = FramedTrack::new(0.0);
        f.moved((500.0, 500.0));
        assert!(f.pressed());
        f.app.handle_event(AppEvent::Tab(crate::event_tabs::TabEvent::New));
        let before = f.app.cur.song_doc.song().clone();
        f.moved((600.0, 500.0));
        assert!(!f.editor.is_dragging());
        assert_eq!(*f.app.cur.song_doc.song(), before);
    }
}
