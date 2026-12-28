//! S4b Phase D: arrangement widget の release-commit フェーズ (各 drag session の release で
//! 1 度だけ `Edit<AppData>` を発行 + shortcut / wheel / double-click / secondary-click)。
//! `arrangement()` から抽出。
//!
//! r.md #77: 旧実装は immediate-mode の geometry / session を **33 個の明示引数**で受けていた。
//! 現在はフレーム不変の地形を `&ArrangementFrame`、 release フレームで `take()` した session を
//! `ReleasedSessions` にまとめて **4 引数**。

use super::*;
use crate::event_range::{RangeEvent, RangeMoveMode, RowDest};
use crate::event_section::SectionEvent;
use daw_ui_core::PointerFrame;

/// セクション帯の編集を `handle_event` に通す `Edit` (1 操作 = 1 undo step + 操作名)。
fn section_edit(ev: SectionEvent) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Section(ev)))
}

/// **`f` / `released` から旧引数名へ 1 度だけ束ね直してから本体に入る。**
///
/// r.md #77 の release.rs に対するスコープは「**署名だけ**縮める」 (計画 §0)。 wheel /
/// double-click / secondary-click / marquee の切り出しは別件なので、 1,300 行の本体は
/// 1 byte も動かさない。 束ね直しは `ArrangementFrame` を導入する前の引数と同じものを
/// 同じ名前で借り直しているだけで、 新しい状態の複製ではない
/// (旧 `*_copy` / `*_clone` 別名群は render / run 側の話で、 ここには 1 つも無い)。
///
/// **本体の `ui.widget_state(wid)` 読みを `released.*` / `live.*` に置き換えないこと。**
/// `marquee_press` は 11 session の `is_none()` を **`widget_state` から**読む。 この読みは
/// `marquee_zone_ok` が `pointer.primary_just_pressed` を要求するので **press フレームで走る**
/// — つまり「同フレームの `press::dispatch` が起動したばかりの session」 を見なければ
/// 正しくない。 しかも読む 11 個には `LiveSessions` が意図的に外した
/// `automation_lane_resize_drag` / `track_row_resize_drag` / `playhead_drag` が含まれる。
/// `released.*` は release フレームでしか埋まらず、 `live` は 3 つを持たないので、
/// **どちらに差し替えても現行と等価にならない**。
/// `commit_releases` は毎フレーム呼ばれることを忘れないこと。
pub(super) fn commit_releases(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    response: &mut ArrangementResponse,
    released: ReleasedSessions,
) {
    let pointer: PointerFrame = f.pointer;
    let view: ArrangementView = f.view;
    let style: &ArrangementStyle = f.style;
    let master_row: Option<&ArrangementMasterRow> = f.master_row;
    let sections: &[SectionView] = f.sections;
    let visible_tracks: &[ArrangementTrack] = &f.visible_tracks;
    let press_tops: &[f32] = &f.tops;
    let lanes: Rect = f.lanes;
    let ruler: Rect = f.ruler;
    let arranger_rect: Rect = f.arranger_rect;
    let arranger_lane_h: f32 = f.arranger_lane_h;
    let beat_per_px: f64 = f.beat_per_px;
    let zoom_x_px_per_beat: f32 = f.zoom_x_px_per_beat;
    let ReleasedSessions {
        clip_drag: clip_drag_release,
        range_drag: range_drag_release,
        clip_short_click_pos,
        automation_short_click,
        fade_drag: fade_drag_release,
        point_drag: point_drag_release,
        automation_clip_drag: automation_clip_drag_release,
        automation_segment_bend: automation_segment_bend_release,
        lane_resize: lane_resize_drag_release,
        section_drag: section_drag_release,
        loop_drag: loop_drag_release,
        pending_drop,
        // `viewport_key` に混ぜるための hash で、 読むのは `render::dispatch` (`Overlays` 経由)。
        // release commit 側の消費者はいない。
        pending_reorder_hash: _,
    } = released;
        // ---- shortcut: Delete ----
        // r.md #43: widget 内蔵の Delete ハンドラは **撤去した**。 `dispatch_shortcuts`
        // (view/root.rs) が arrangement 描画より前に走り `Ui::take_shortcut` で 1 度きり
        // 消費するので、 ここに書いた handler は構造的に到達不能な死蔵コードだった
        // (かつ「clip が無ければ選択トラックの先頭を 1 本だけ positional index で削除」
        // という root の arbiter と食い違う旧仕様を温存していた)。
        // 削除規則の SSoT は root の単一 arbiter (`AppData::edit_surface` →
        // `delete_for_surface`) 1 本。

        // ---- clip drag release → MoveClips / ResizeClips ----
        // M9 Phase 60: anchor 0 の掴んだ端を `view.snap.snap_delta_at_pivot` で絶対位置に吸着させ、
        // その差分を全 anchor に適用。 Resize の min_len は snap unit に合わせる。 下限は model の
        // `MIN_CLIP_LEN_BEATS` (= `resize_clip` の clamp と同じ値。 r.md #68: overlay 側と
        // 揃えないと最小長付近で preview ≠ commit)。
        // **alt は drag 中の最終 `nd.last_alt` を真値とする** — release frame の `pointer.modifiers.alt`
        // は OS event 順序 (ModifiersChanged が MouseInput(Released) より先に届く) によって false に
        // 化けることがあるため信用しない。 `last_alt` は continuation frame で更新され release frame
        // では `allow_update = false` で保持されるので OS event 順序に依存しない。 overlay の snap
        // 判定とも同一値で確定し、 「release で grid に飛ぶ」 不整合が起きない。
        // r.md #87: ランチャー帯の上で離したら、アレンジ側の移動ではなく
        // 「セルへ落とした」意図 (`DropClipsToCells`) に振り替える。
        let clip_drag_release = clip_drag_release
            .filter(|nd| !launcher::release::take_arrangement_drop(f, nd, response));
        if let Some(nd) = clip_drag_release {
            let release_alt = nd.last_alt;
            let (beat_delta, track_delta): (f64, i32) = {
                let dx = nd.last_mouse.0 - nd.anchor_mouse.0;
                let raw = f64::from(dx) * beat_per_px;
                // 絶対位置 snap (overlay と一貫)。 詳細は `compute_clip_drag_beat_delta` を参照。
                let snapped = compute_clip_drag_beat_delta(
                    &nd,
                    raw,
                    &view.snap,
                    zoom_x_px_per_beat,
                );
                // track 方向は y→visible 行 index 解決の差 (per-track 行高 / lane 展開対応、
                // overlay と同 helper)。
                let td = compute_clip_drag_track_delta(&nd, press_tops, view.track_row_h);
                (snapped, td)
            };
            let min_len = f.min_clip_len(release_alt);
            match nd.kind {
                // 動かすのは**常に範囲** (`docs/plan_range_selection.md` §6)。
                // press 時に確定した `move_range` を、拍 delta とトラック写像で運ぶ。
                // Ctrl / Ctrl+Shift は「動かす」代わりに「複製して置く」。
                ClipDragKind::Move => commit_clip_move(
                    ui,
                    &nd,
                    visible_tracks,
                    master_row.is_some(),
                    beat_delta,
                    track_delta,
                ),
                // r.md #68: 端 drag の (start, len) は **preview と同じ関数** で出す
                // (`resize_preview_start_len` = ゴーストの矩形 / ゴーストの中身 /
                // ここ の 3 箇所の SSoT)。 以前は左右で別々に同じ式を写経していて、
                // 片方の clamp を直すと preview ≠ commit に割れる構造だった。
                ClipDragKind::ResizeRight | ClipDragKind::ResizeLeft => {
                    let mut deltas: Vec<ResizeClipDelta> = Vec::new();
                    for a in &nd.anchors {
                        let (new_start, new_len) = resize_preview_start_len(
                            a.start_beat,
                            a.len_beats,
                            nd.kind,
                            beat_delta,
                            min_len,
                        );
                        if (new_start - a.start_beat).abs() > 1e-6
                            || (new_len - a.len_beats).abs() > 1e-6
                        {
                            deltas.push(ResizeClipDelta {
                                key: a.key,
                                prev_start: a.start_beat,
                                prev_len: a.len_beats,
                                next_start: new_start,
                                next_len: new_len,
                                stretch: nd.last_shift,
                            });
                        }
                    }
                    if !deltas.is_empty() {
                        ui.push_edit({ let v_d = deltas; Edit::mutate(move |app: &mut AppData| { for d in &v_d { if let Some(target) = live_clip_key(app, d.key) { app.handle_event(AppEvent::ResizeClip { target, start_beat: d.next_start, length: d.next_len, stretch: d.stretch }); } } }) });
                    }
                }
            }
        }

        if let Some(event) = fade_drag_release.and_then(|d| d.commit(beat_per_px)) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
        }

        if let Some(pd) = point_drag_release {
            release_lanes::point(ui, f, response, &pd);
        }
        if let Some(s) = automation_segment_bend_release {
            curve::set_curve(ui, s.point, s.bend.changed());
        }

        // ---- M14 Phase 63n-5 (#030): automation_lane_resize_drag release → SetLaneHeight ----
        // drag 中は per-frame emit で live update 済 (lane_default_drag と同 pattern)。
        // release frame は 1 度だけ最終値を `SetLaneHeight { prev: anchor, next: end }` で発行。
        // anchor と同値なら no-op (= ユーザが splitter を click したけど drag しなかったケース)。
        if let Some(rd) = lane_resize_drag_release {
            let dy = rd.last_mouse_y - rd.anchor_mouse_y;
            let raw = f32::from(rd.anchor_height_px) + dy;
            // M14 Phase 63n-6 (#031): release も runtime clamp (style.max ∧ lanes.h)。
            let end = clamp_height_px(raw, MIN_ARRANGE_LANE_H_PX, effective_lane_max_height(lanes));
            if end != rd.anchor_height_px {
                ui.push_edit({ let v_lane = rd.lane; let v_prev = rd.anchor_height_px; let v_next = end; Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetLaneHeight { track_id: v_lane.track, lane_id: v_lane.lane, prev_px: v_prev, next_px: v_next }); }) });
            }
        }

        // ---- M14 Phase 63n-3 (#028): automation_clip_drag release ----
        // r.md #87: ランチャー帯の上で離したら、レーン行のセルへ落とした意図
        // (`DropClipsToCells`) に振り替える (MIDI / オーディオの clip drag と同じ口)。
        if let Some(acd) = automation_clip_drag_release
            && !launcher::release::take_automation_drop(f, &acd, response)
        {
            acd.commit(ui, f, response);
        }

        // ---- automation クリップの名前帯から始めた範囲移動の短 click ----
        // 掴んだ automation クリップの選択 (単独 drag の demote と同じ経路)。
        if let Some((key, shift, ctrl)) = automation_short_click
            && !ui.has_open_popups()
        {
            lane_clip_drag::click(ui, f, response, key, shift, ctrl);
        }

        // ---- short click on lanes (drag<16px) → SelectClips ----
        // context menu 等の popup が開いている間は、 menu item への click が背景の
        // arrangement にも届いて「空きレーン click」と誤判定され選択がクリアされる
        // (context menu は capture_input==false で background pointer を mask しない)。
        // popup が開いている frame は clip 選択の click を処理しない (r.md #14)。
        if let Some(((cx, cy), click_ctrl, click_shift)) = clip_short_click_pos
            && lanes.contains(cx, cy)
            && !ui.has_open_popups()
        {
            // 「消すものがあるか」は **選択の SSoT (時間範囲)** で見る。
            // 導出値の `selected_clips` で代用すると、範囲だけ引いてクリップに
            // 掛かっていないとき (= 導出が空) にその範囲がハイライトされたまま
            // 消せない。
            let had_range = f.time_selection.is_some();
            // r.md #35: clip click を全選択面共通の `SelectModifier` に統一
            // (`docs/plan_selection_modifiers.md` §3)。 無修飾 = Single / Ctrl = Toggle /
            // Shift = RangeFromAnchor (= 可視 track 行 × 時間の長方形ブロック)。
            // 旧実装の Shift = Union は **到達不能な dead code** だった (press 側 gate が
            // Shift を marquee (#75) に渡し、 その marquee は 0 サイズ矩形で何も拾わなかった)。
            // modifier は session の careful-update 値 (release frame の生読みは
            // ModifiersChanged 先行 race で Single に化ける)。
            //
            // アンカーは `SelectionState.clip_anchor` が所有する (SSoT)。 widget へ引数で
            // 流さず **Edit closure 内で apply 時に読む**、 = 同 frame の他 Edit と順序が付き、
            // 「選択集合の末尾」 のような派生値に依存しない。
            let hit = clip_hit(visible_tracks, press_tops, view, lanes, cx, cy, style.resize_handle_px);
            if let Some((hit_key, _)) = hit {
                // 選択の SSoT は時間範囲 1 本なので、修飾キーの意味は 2 つだけ:
                // 無修飾 = そのクリップの占有区間へ張り直す / Ctrl・Shift = 外接まで広げる。
                // Live 実機と同じく、離れた 2 クリップを拾うと**間のクリップも入る**
                // (`docs/plan_range_selection.md` §3)。
                let additive = click_ctrl || click_shift;
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SelectClip { target: hit_key, additive });
                }));
                response.selection_changed = true;
            } else if had_range {
                // 空きレーンの短 click → 選択クリア。
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SetClipSelection(Vec::new()));
                }));
                response.selection_changed = true;
            }
            if let Some(idx) = track_index_from_y(cy, lanes.y, press_tops)
                && let Some(t) = visible_tracks.get(idx)
            {
                let beat = px_to_beat(cx, lanes.x, lanes.w, view);
                response.clicked_at_track_beat = Some((t.id, beat));
            }
        }

        // ---- 時間範囲のドラッグ release → SetTimeSelection ----
        // 旧・矩形選択 (marquee) と投げ縄 (lasso) を置き換えた 1 本
        // (`docs/plan_range_selection.md` §3.1 / §3.3)。 起動は `press_lanes::range_zone`。
        //
        // 範囲 = 「掴んだ拍 〜 いまの拍」 × 「掴んだ y 〜 いまの y が横切った行」。
        // 行はトラック行とオートメーションレーン行の両方で、**実際に横切った行だけ**が
        // 入る (追従設定は編集にだけ効き、範囲の見た目は変えない)。
        // スナップは drag 中の Alt が真値 (`rd.last_alt`、離す = 有効 / 押す = 無効)。
        // 幅ゼロ (= ただのクリック) なら選択解除。
        if let Some(rd) = range_drag_release {
            let cur_beat = px_to_beat(rd.last_mouse.0, lanes.x, lanes.w, view);
            let (a_beat, b_beat) = (
                view.snap.snap_beat(rd.anchor_beat, rd.last_alt, zoom_x_px_per_beat),
                view.snap.snap_beat(cur_beat, rd.last_alt, zoom_x_px_per_beat),
            );
            let (y0, y1) = if rd.anchor_y <= rd.last_mouse.1 {
                (rd.anchor_y, rd.last_mouse.1)
            } else {
                (rd.last_mouse.1, rd.anchor_y)
            };
            let rows = arrangement_row_layout(visible_tracks, view.track_row_h);
            let mut lane_refs: Vec<common::model::LaneRef> = Vec::new();
            for row in &rows {
                let top = lanes.y - view.track_top + row.content_top;
                if top + row.height <= y0 || top >= y1 {
                    continue;
                }
                lane_refs.push(match row.key {
                    ArrangementRowKey::Track(id) => common::model::LaneRef::Track(id),
                    ArrangementRowKey::Lane(key) => common::model::LaneRef::Automation(key),
                });
            }
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetTimeSelection {
                    start_beat: a_beat.min(b_beat).max(0.0),
                    end_beat: a_beat.max(b_beat).max(0.0),
                    lanes: lane_refs,
                });
            }));
            response.selection_changed = true;
        }

        // ---- loop drag release → SetLoopRange ----
        // M14 Phase 63j (#024): snap 適用済 endpoints を overlay と共通の helper で計算。
        // alt は `ld.last_alt` を真値とし、 release frame の `pointer.modifiers.alt` を直接見ない
        // (clip_drag と同じ理由 — OS event 順序で false 化する race を回避)。
        if let Some(ld) = loop_drag_release {
            let cur_beat = px_to_beat(ld.last_mouse_x, ruler.x, ruler.w, view);
            let (start, end) =
                compute_loop_drag_endpoints(&ld, cur_beat, &view.snap, zoom_x_px_per_beat);
            ui.push_edit({ let v_s = start; let v_e = end; Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetLoopRange { start: v_s, end: v_e }); }) });
        }

        // ---- M14 Phase 63c (#016): track header drag release → SetTrackParent ----
        // dist < 16px → click 格下げ (modifier-aware なトラック選択に任せる、 後続 loop の clicked_track 経路)
        // dist >= 16px → 上で計算した `pending_drop` を SetTrackParent として 1 度発行。
        // sibling reorder も同 variant (parent 不変 + anchor_after 指定)。
        // 適用 (実在 / 依存の循環の拒否 / undo) は handler → `Song::move_tracks` 1 本が持つ。
        if let Some((track_ids, parent_id, anchor_after)) = pending_drop {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetTrackParent { track_ids, parent_id, anchor_after });
            }));
        }

        // ---- wheel: Ctrl=zoom_x / Alt=zoom_y (row_h) / Shift=scroll_x / plain=track_top ----
        // M14 Phase 104 (daw_01 #075): wheel を **ruler 下の content 全域** (`header_pane` + `lanes`) で
        // 取得する。 左の track header 列 (master row header / automation lane header を含む) の上でも
        // 縦操作 (plain=scroll / Alt=zoom_y) が効く。 横操作 (Ctrl=zoom_x / Shift=scroll_x) は beat anchor
        // (`mx - lanes.x`) が header 上 (`mx < lanes.x`) では意味を成さないため header 上では無視する
        // (= `over_lanes` で gate)。 lanes 上の 4 操作はすべて従来どおり (header_w==0 なら content 全域 ==
        // lanes、 over_lanes は常に true で旧挙動と byte 互換)。
        // r.md #87: ランチャー帯も縦スクロールの取得域に含める (行はヘッダ / 帯 /
        // レーンで共有なので、帯の上でホイールを回しても行が動くのが正しい)。
        let content_below_ruler = f.content_below_ruler;
        let scroll = ui.take_scroll_in_rect(content_below_ruler);
        if scroll.1.abs() > 0.0 || scroll.0.abs() > 0.0 {
            // dx = 横ホイール軸 (チルトホイール / トラックパッド水平)。 入力層で
            // px 化済なので Shift+縦ホイールの ×4 は掛けず、 縦の plain scroll と同じ 1:1 で横へ流す。
            let (dx, dy) = scroll;
            // header pane 上 (`mx < lanes.x`) では横軸操作 (Ctrl / Shift / 横ホイール) を無視。
            // pointer.pos は take_scroll_in_rect が `content_below_ruler.contains` を満たして Some を保証済。
            let over_lanes = pointer.pos.is_some_and(|(mx, _)| mx >= lanes.x);
            let scroll_x_by = |ui: &mut Ui<'_, AppData>, delta_px: f32| {
                let delta = -f64::from(delta_px) * beat_per_px;
                ui.push_edit({ let v_b = view.scroll_beat_raw + delta; Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetArrangeScroll(v_b)); }) });
            };
            if pointer.modifiers.ctrl && over_lanes {
                // M14 Phase 61a (#011): wheel up = zoom in (符号反転)、 1 ノッチで ~20% 変化
                // (係数 0.005 → 0.0015、 Cubase/Live 同等)、 SetZoomX を絶対値送信に統一
                // (旧設計は factor 0.55..1.82 を直送りで daw_01 の clamp(2, 400) で必ず 2 に
                // 張り付き ruler 1〜100 圧縮を起こしていた)。 SetTrackRowH と同パターン。
                // M14 Phase 61a follow-up: マウス位置を anchor に zoom (Cubase/Live 標準)、
                // SetScrollX を同 frame で発行して beat_at_mouse を維持。
                let factor = (dy * 0.0015).exp();
                let new_zoom = (zoom_x_px_per_beat * factor).clamp(view.zoom_range.0, view.zoom_range.1);
                if let Some((mx, _)) = pointer.pos {
                    let beat_at_mouse =
                        view.start_beat + f64::from(mx - lanes.x) * beat_per_px;
                    let new_beat_per_px = 1.0 / f64::from(new_zoom);
                    let new_start = beat_at_mouse - f64::from(mx - lanes.x) * new_beat_per_px;
                    ui.push_edit({ let v_b = new_start.max(0.0); Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetArrangeScroll(v_b)); }) });
                }
                ui.push_edit({ let v_z = new_zoom; Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetArrangeZoom(v_z)); }) });
            } else if pointer.modifiers.alt {
                // M10 Phase 48 / M14 Phase 61a (#011): Alt+wheel で row_h 縦ズーム (exp curve、
                // wheel up = zoom in)、 マウス y 位置を anchor に SetTrackTop で画面位置維持。
                // M14 Phase 63n-6 (#031): 加えて **automation lane の height_px も同 factor で scale** —
                // user feedback「Alt+wheel で MIDI track と automation lane が同時に変わってほしい」 を
                // 反映。 visible track の visible lane に `SetLaneHeight` を 1 件ずつ発行 (= caller が
                // 各 lane を update、 lane.height_px は per-track row_h と独立に持つので並列で OK)。
                let factor = (dy * 0.0015).exp();
                let new_h = view.track_row_h * factor;
                if let Some((_, my)) = pointer.pos
                    && view.track_row_h > 0.0
                {
                    let abs_pos = (f64::from(my - lanes.y) + f64::from(view.track_top))
                        / f64::from(view.track_row_h);
                    #[allow(clippy::cast_possible_truncation)]
                    let new_top =
                        (abs_pos * f64::from(new_h) - f64::from(my - lanes.y)).max(0.0) as f32;
                    ui.push_edit({ let v_t = new_top; Edit::mutate(move |app: &mut AppData| { app.cur.view.look.arrange_track_top = v_t.max(0.0); }) });
                }
                ui.push_edit({ let v_h = new_h; Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetArrangeTrackRowH(v_h)); }) });

                // M14 Phase 63n-6 (#031): visible lane / per-track row override も同 factor で scale。
                // user feedback「Track 4 を drag で大きくした後 Alt+wheel で縮めても override が
                // 残ったまま」 → 各 override を factor 倍する。 個別差は scale 中保持 (lane1=100,
                // lane2=60 → lane1=70, lane2=42)、 enough wheel で min に収束 (= 個別差は残るが、
                // ユーザは引き続き wheel で全体を縮められる)。
                let lane_min = MIN_ARRANGE_LANE_H_PX;
                let lane_max = effective_lane_max_height(lanes);
                for t in visible_tracks {
                    // per-track row 高さ override (= `t.row_h.is_some()`) も factor 倍。 None
                    // (= view default 追従) は SetTrackRowH 経由で既に追従するので scale 不要。
                    if let Some(row_h) = t.row_h {
                        let scaled = f32::from(row_h) * factor;
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let new_t_h = scaled.round().clamp(1.0, f32::from(u16::MAX)) as u16;
                        if new_t_h != row_h {
                            ui.push_edit({ let v_track = t.id; let v_prev = row_h; let v_next = new_t_h; Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetSingleTrackRowH { track_id: v_track, prev_px: v_prev, next_px: v_next }); }) });
                        }
                    }
                    if t.automation_lanes_collapsed {
                        continue;
                    }
                    for lane in &t.automation_lanes {
                        if !lane.visible || lane.height_px == 0 {
                            continue;
                        }
                        let scaled = f32::from(lane.height_px) * factor;
                        let new_lane_h = clamp_height_px(scaled, lane_min, lane_max);
                        if new_lane_h != lane.height_px {
                            ui.push_edit({ let v_lane = AutomationLaneKey {
                                    track: t.id,
                                    lane: lane.id,
                                }; let v_prev = lane.height_px; let v_next = new_lane_h; Edit::mutate(move |app: &mut AppData| { app.handle_event(AppEvent::SetLaneHeight { track_id: v_lane.track, lane_id: v_lane.lane, prev_px: v_prev, next_px: v_next }); }) });
                        }
                    }
                }
            } else if pointer.modifiers.shift && over_lanes {
                // r.md #53: 差分加算の基準は **スナップ前** の連続値。 表示原点
                // (view.start_beat) に足すと 1px 未満の端数が毎フレーム捨てられる
                // (`scroll_x_by` が `scroll_beat_raw` 基準で加算する)。
                scroll_x_by(ui, dy * 4.0 + dx);
            } else if !pointer.modifiers.ctrl && !pointer.modifiers.shift {
                // 横ホイール軸は修飾なしで横スクロール (縦軸と独立に同フレームで両方効く)。
                if over_lanes && dx.abs() > 0.0 {
                    scroll_x_by(ui, dx);
                }
                // plain wheel (= 縦 scroll)。 header / lanes どちらの上でも同一挙動。 `!ctrl && !shift`
                // guard は header 上で横操作キーが押されているときに plain scroll へ落ちないため
                // (lanes 上では ctrl は上の分岐、 shift は直上の分岐で既に消費されここへ来ない)。
                // M14 Phase 115 (daw_01 #088): dy は入力層で px 化済 (LINE_HEIGHT_PX=40/line)。
                // 旧実装の追加 ×8 は二重スケール (1 ノッチ 320px ≈ 8 行) だったので撤去し、 scroll_area
                // と同じ「入力層の px delta をそのまま使う」 に揃える (1 ノッチ ≈ 40px ≈ 1 行)。
                if dy.abs() > 0.0 {
                    let new_top = (view.track_top - dy).max(0.0);
                    ui.push_edit({ let v_t = new_top; Edit::mutate(move |app: &mut AppData| { app.cur.view.look.arrange_track_top = v_t.max(0.0); }) });
                }
            }
        }

        // ---- M14 Phase 127 (daw_01 #105): Arranger section drag release dispatch ----
        // overlay (preview) と同じ `compute_section_drag_beat_delta` で確定値を計算 (release で grid に
        // 飛ぶ不整合を構造的に回避)。 alt は session の `last_alt` を真値とする (clip_drag と同 pattern)。
        if let Some(sd) = section_drag_release {
            let raw_px_delta = sd.last_mouse.0 - sd.anchor_mouse.0;
            let raw_beat_delta = f64::from(raw_px_delta) * beat_per_px;
            let dist = raw_px_delta.abs();
            let delta =
                compute_section_drag_beat_delta(&sd, raw_beat_delta, &view.snap, zoom_x_px_per_beat);
            match sd.kind {
                SectionGesture::Create => {
                    // 範囲 drag のみ作成 (単純 click は dblclick が 1 bar 作成を担当)。
                    if dist >= 4.0 {
                        let other = (sd.anchor_press_beat + delta).max(0.0);
                        let start = sd.anchor_press_beat.min(other);
                        let len = (sd.anchor_press_beat - other).abs();
                        if len >= SECTION_MIN_LEN_BEATS {
                            ui.push_edit(section_edit(SectionEvent::Create { start, len }));
                        }
                    }
                }
                SectionGesture::Move => {
                    if dist < 4.0 {
                        // M14 Phase 128 (#106): 短 click (jitter 未満) = 選択 + 帯ジャンプを併発。 drag して
                        // いないので Ctrl は Toggle-select (Duplicate は dist>=4 の Ctrl+drag のみ)。 modifier は
                        // Shift=RangeFromAnchor / Ctrl=Toggle / 無=Single (track header click と同 idiom)。
                        let modifier = if sd.last_shift {
                            SelectModifier::RangeFromAnchor
                        } else if sd.last_ctrl {
                            SelectModifier::Toggle
                        } else {
                            SelectModifier::Single
                        };
                        ui.push_edit({ let v_id = sd.section_id; let v_mod = modifier; Edit::mutate(move |app: &mut AppData| { app.apply_select_section(v_id, v_mod); }) });
                        ui.push_edit({ let v_beat = sd.anchor_start.max(0.0); Edit::mutate(move |app: &mut AppData| { app.seek_playhead_to(v_beat); }) });
                    } else if sd.last_ctrl {
                        // r.md #71 同件: 複製も overlay (ghost) と **同じ**
                        // `section_duplicate_dest` を通す。 close しない ぶん障害物の集合が
                        // 移動とは違う (全帯・現在位置のまま) だけで、解決自体は必要。
                        let dest_start = section_duplicate_dest(sections, &sd, delta);
                        ui.push_edit(section_edit(SectionEvent::Duplicate { id: sd.section_id, dest_start }));
                    } else {
                        // r.md #71: overlay (ghost) と **同じ** `section_move_dest`。
                        let start = section_move_dest(sections, &sd, delta);
                        ui.push_edit(section_edit(SectionEvent::Move { id: sd.section_id, start }));
                    }
                }
                SectionGesture::ResizeLeft => {
                    // 左端 drag: start/len 両方変化。 start は 0 以上 & 右端 - 最小長 を越えない sanity floor。
                    let right = sd.anchor_start + sd.anchor_len;
                    let next_start = (sd.anchor_start + delta)
                        .clamp(0.0, (right - SECTION_MIN_LEN_BEATS).max(0.0));
                    let next_len = (right - next_start).max(SECTION_MIN_LEN_BEATS);
                    ui.push_edit(section_edit(SectionEvent::Resize { id: sd.section_id, start: next_start, len: next_len }));
                }
                SectionGesture::ResizeRight => {
                    // 右端 drag: len のみ変化 (start 固定)。
                    let next_len = (sd.anchor_len + delta).max(SECTION_MIN_LEN_BEATS);
                    ui.push_edit(section_edit(SectionEvent::Resize { id: sd.section_id, start: sd.anchor_start, len: next_len }));
                }
            }
        }

        // ---- M14 Phase 127 (daw_01 #105): Arranger レーンの double-click ----
        //  - section 帯上 (in-rect) → `BeginRename` (帯名 dblclick で改名開始、 トラック名と同 idiom)
        //  - 空きレーン (帯の外、 隣接する resize ハンドル拡張部も含む) → `CreateSection` (既定長 1 bar)
        // rename 判定は `section_hit` (resize ハンドルを ±px 外側拡張) でなく `section_at_inrect`
        // (帯内のみ) を使う。 拡張ハンドルは drag の掴みやすさ用で、 「帯のすぐ隣の空白」 の dblclick を
        // 隣 section の rename に化けさせていた。 帯外の dblclick は空きレーン扱いで CreateSection に回る。
        if arranger_lane_h > 0.0
            && let Some((cx, cy)) = ui.take_double_click_in_rect(arranger_rect)
        {
            if let Some(sid) = section_at_inrect(sections, arranger_rect, view, cx, cy) {
                let target = crate::state::RenameTarget::Section(sid);
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::BeginRename { target, surface: crate::state::RenameSurface::Header });
                }));
            } else {
                let raw_beat = px_to_beat(cx, arranger_rect.x, arranger_rect.w, view);
                let start = view
                    .snap
                    .snap_beat(raw_beat, pointer.modifiers.alt, zoom_x_px_per_beat)
                    .max(0.0);
                ui.push_edit(section_edit(SectionEvent::Create { start, len: beats_per_bar(view.time_sig) }));
            }
        }

        // ---- M14 Phase 127 (daw_01 #105): Arranger レーンの secondary (右) click ----
        // section 帯上 (in-rect) のみ `SecondaryClickSection { id, pos }` を発火 (caller が `pos` に
        // コンテキストメニューを開く、 `SecondaryClickEmpty` と同 idiom)。 空きレーン上の右クリックは no-op。
        // dblclick rename と同じく point gesture なので `section_at_inrect` (帯内のみ) を使う。
        // resize ハンドル拡張 (`section_hit`) だと帯のすぐ隣の空白の右クリックで隣 section のメニューが出る。
        if arranger_lane_h > 0.0
            && let Some((cx, cy)) = ui.take_secondary_click_in_rect(arranger_rect)
            && let Some(sid) = section_at_inrect(sections, arranger_rect, view, cx, cy)
        {
            ui.push_edit({ let v_id = sid; let v_pos = (cx, cy); Edit::mutate(move |app: &mut AppData| { app.cur.peph.section_menu = Some((v_id, v_pos)); app.cur.peph.section_menu_open = true; }) });
        }

        // ---- double-click (lanes 内で clip / lane body / 空白 track row) ----
        // clip hit (track row 内 clip rect) → レーン (`release_lanes::double_click`) → track row の空き。
        if let Some((cx, cy)) = ui.take_double_click_in_rect(lanes) {
            if let Some((hit_key, _)) =
                clip_hit(visible_tracks, press_tops, view, lanes, cx, cy, style.resize_handle_px)
            {
                ui.push_edit({ let v_key = hit_key; Edit::mutate(move |app: &mut AppData| { if let Some(target) = live_clip_key(app, v_key) { app.open_arranged_clip(target); } }) });
            } else if release_lanes::double_click(ui, f, (cx, cy)) {
            } else if let Some(idx) = track_index_from_y(cy, lanes.y, press_tops)
                && let Some(t) = visible_tracks.get(idx)
                // M14 Phase 63n-10 (#034): master row 上で MIDI clip 作成 (`DoubleClickEmpty`) を発火しない
                // (= daw_01 #034 §G 確認、 master row の body 部は automation lane の clip dblclick のみ
                // 受け付け、 main row body は clip 概念を持たない)。
                && t.id != MASTER_TRACK_ID
            {
                // track row の空き dblclick (lane row は上の分岐が受けている)。
                let track_row_top = press_tops[idx];
                if cy < track_row_top + effective_track_row_h(t, view.track_row_h) {
                    let raw_beat = px_to_beat(cx, lanes.x, lanes.w, view);
                    // M9 Phase 45f: dblclick beat も widget 内 snap (#010 [Replied])。 daw_01 側で
                    // `beat.floor()` を消せるようになる。 single frame の click なので drag state は
                    // 関与せず、 直接 `pointer.modifiers.alt` を読んでよい。
                    let beat = view.snap.snap_beat(
                        raw_beat,
                        pointer.modifiers.alt,
                        zoom_x_px_per_beat,
                    );
                    ui.push_edit({ let v_track = t.id; let v_start = (beat).max(0.0); Edit::mutate(move |app: &mut AppData| { if let Some(t_idx) = app.cur.song_doc.song().track_index_by_id(v_track) { app.handle_event(AppEvent::CreateClip { track: t_idx as u32, start_beat: v_start }); app.show_piano_roll(); } }) });
                }
            }
        }

        // ---- secondary (右) click in 空きレーン → SecondaryClickEmpty (daw_01 #071) ----
        // `DoubleClickEmpty` と対になる secondary 版。 clip もレーンも無い
        // 「真の空き track row」 上の右クリックのみ発火する (= 上の dblclick 経路の
        // 空き track row branch と同じ exclusion)。 clip / automation lane 上の右クリックは
        // caller (daw_01) の clip context menu 用に握りつぶさず素通しする (= take はするが
        // consume しない `take_secondary_click_in_rect` の設計)。 beat は widget 内で snap 済み、
        // pos は menu anchor 用の右クリック viewport 座標。
        if let Some((cx, cy)) = ui.take_secondary_click_in_rect(lanes) {
            let layout = LaneLayout::of(f);
            let point = layout.point_at((cx, cy), f.selected_automation_points);
            response.automation_point_menu = point.map(|key| ((cx, cy), key));
            let on_clip =
                clip_hit(visible_tracks, press_tops, view, lanes, cx, cy, style.resize_handle_px)
                    .is_some();
            let on_lane = layout.at_y(cy).is_some();
            if !on_clip
                && !on_lane
                && let Some(idx) = track_index_from_y(cy, lanes.y, press_tops)
                && let Some(t) = visible_tracks.get(idx)
                // master row は clip 概念を持たないため発火しない (DoubleClickEmpty と同じ)。
                && t.id != MASTER_TRACK_ID
            {
                let track_row_top = press_tops[idx];
                if cy < track_row_top + effective_track_row_h(t, view.track_row_h) {
                    let raw_beat = px_to_beat(cx, lanes.x, lanes.w, view);
                    // dblclick と同じく widget 内 snap。 single frame の press なので drag state は
                    // 関与せず直接 `pointer.modifiers.alt` を読んでよい。
                    let beat =
                        view.snap.snap_beat(raw_beat, pointer.modifiers.alt, zoom_x_px_per_beat);
                    ui.push_edit({ let v_track = t.id; let v_beat = (beat).max(0.0); let v_pos = (cx, cy); Edit::mutate(move |app: &mut AppData| { app.cur.peph.clip_create_menu = Some((v_track, v_beat, v_pos)); app.cur.peph.clip_create_menu_open = true; }) });
                }
            }
        }
}

/// クリップ / 範囲の Move を確定する (`commit_releases` から切り出し — 関数の
/// ネスト budget のため。中身は移動前と同じ)。
///
/// 行き先は **可視行の index** で解く。`docs/plan_project_tabs.md` §5.6:
/// 最終行より下 (= 行の無い余白) に落ちた行は「新しいトラック」([`RowDest::NewTrack`]) で、
/// id は編集の中で採ってから解決する (Ableton Live と同じ。ゴースト `drag_preview_geometry` も
/// 同じ行に描く)。上端だけは master 行 (クリップを持てない) を避けて clamp する。
fn commit_clip_move(
    ui: &mut Ui<'_, AppData>,
    nd: &ClipDragSession,
    visible_tracks: &[ArrangementTrack],
    has_master_row: bool,
    beat_delta: f64,
    track_delta: i32,
) {
    // master_row 有りなら visible_tracks[0] は synthetic master (id=MASTER_TRACK_ID)。
    // clip drop 先から master を除外 (track_header drag / DoubleClickEmpty と同じ guard)。
    let min_idx_i32 = i32::from(has_master_row);
    // 範囲が掛かっているトラック行の写像 `(移動元, 行き先の可視行 index)`。
    // `track_rows` は press 時に確定した範囲の全トラック行 (クリップの有無を問わない)。
    let visible_ids: Vec<u32> = visible_tracks.iter().map(|t| t.id).collect();
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let n_visible = visible_ids.len() as i32;
    // **中身を運ぶ行だけ**が新しいトラックを要る。範囲に入っているだけの空の行まで
    // 数えると、ゴーストには何も出ていないのに誰も使わないトラックが増える
    // (行き先の無い空の行は `resolve_row_dests` が元の行に留める)。
    let carries = |track: u32| -> bool {
        nd.anchors.iter().any(|a| a.key.track_id == track)
            || nd.automation_anchors.iter().any(|a| a.key.track == track)
    };
    let mut dest_rows: Vec<(u32, i32)> = Vec::new();
    let mut new_tracks = 0i32;
    for &(from, t_idx) in &nd.track_rows {
        #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
        let press_i32 = t_idx as i32;
        let new_idx = (press_i32 + track_delta).max(min_idx_i32);
        if carries(from) {
            new_tracks = new_tracks.max(new_idx - n_visible + 1);
        }
        dest_rows.push((from, new_idx));
    }
    #[allow(clippy::cast_sign_loss)]
    let new_tracks = new_tracks.max(0) as usize;
    let (ra, rb) = nd.move_range;
    // automation lane 行だけの範囲 (`dest_rows` 空) でも横移動は成立する
    // (`move_time_range` が範囲の明示 lane を自分で運ぶ)。
    let moved = beat_delta.abs() > 1e-6
        || new_tracks > 0
        || dest_rows.iter().any(|&(from, idx)| {
            #[allow(clippy::cast_sign_loss)]
            let i = idx.max(0) as usize;
            visible_ids.get(i).copied() != Some(from)
        });
    if !moved {
        return;
    }
    // M14 Phase 63e (#019): Move + Ctrl + Shift → 独立コピー、Move + Ctrl → リンクコピー、
    // それ以外 → 移動。`last_ctrl` / `last_shift` は overlay と同じ真値を読むので、release
    // frame の OS event 順序問題に依存せず確定する。Alt は直交 (snap 一時無効のみ) で、
    // 既に `compute_clip_drag_beat_delta` で適用済。
    let mode = RangeMoveMode::from_modifiers(nd.last_ctrl, nd.last_shift);
    // 行の無い余白へ落ちた行のぶんだけトラックを作ってから動かす。足す編集と動かす編集は
    // 1 event = **1 undo 手** (ユーザーの操作は 1 回の drop)。
    let rows = resolve_row_dests(&dest_rows, &visible_ids, new_tracks);
    let ev = RangeEvent::Move { range: (ra, rb), delta_beats: beat_delta, rows, mode };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Range(ev))));
}

/// 行き先の可視行 index を行き先へ解く。可視行を超えた index は、この drop で作る
/// 新しいトラック (`new_tracks` 本) の何本目か。それも超える行 (中身を運ばない行) は元の行に留まる。
fn resolve_row_dests(dest_rows: &[(u32, i32)], visible_ids: &[u32], new_tracks: usize) -> Vec<(u32, RowDest)> {
    dest_rows
        .iter()
        .map(|&(from, idx)| {
            #[allow(clippy::cast_sign_loss)]
            let i = idx.max(0) as usize;
            let dest = match visible_ids.get(i) {
                Some(id) => RowDest::Track(*id),
                None if i - visible_ids.len() < new_tracks => RowDest::NewTrack(i - visible_ids.len()),
                None => RowDest::Track(from),
            };
            (from, dest)
        })
        .collect()
}
