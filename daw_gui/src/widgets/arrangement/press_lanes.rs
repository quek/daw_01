//! lane 領域 (clip 描画域 = `f.lanes`) の press 振り分け。 ゾーンごとに排他なチェーンで、
//! 優先順位は fade の正方形 > clip > automation point > **区間 bend** > automation clip > 時間範囲。
//! 各分岐は消費したことを `PressClaim` に立てて後続を止める。
//!
//! r.md #73: 線は Alt+ドラッグで直接掴んで曲げる。 レーン / 行の高さを変えるのは Alt+ホイール (`release.rs`、
//! ヘッダ列でも効く) と下端のスプリッタ (`press::splitter`)。

use super::*;

/// クリップの占有区間 `[start, end)`。 見えている行に居ないなら `None`。
fn clip_span(f: &ArrangementFrame<'_>, key: ClipKey) -> Option<(f64, f64)> {
    let t = f.visible_tracks.iter().find(|t| t.id == key.track_id)?;
    let c = t.clips.iter().find(|c| c.id == key.clip_id)?;
    Some((c.start_beat, c.start_beat + c.len_beats))
}

/// r.md #109: オートメーションクリップの **名前帯** (掴んで動かせる帯) に `py` が入って
/// いるか。 帯の高さは通常クリップと同じ `clip_content_inset_top`。 クリップが低くて
/// 本体が消えたらクリップ全体が帯 (= 常に移動) — トラック行の `clip_zone` と同じ規則。
/// press (`automation_clip`) と hover cursor (`cursor.rs`) の両方がこれを引く。
pub(super) fn automation_clip_in_header(clip_rect: Rect, py: f32, style: &ArrangementStyle) -> bool {
    let header_h = draw::clip_content_inset_top(style).min(clip_rect.h);
    py < clip_rect.y + header_h
}

/// fade の正方形 → クリップの移動 / リサイズ。正方形を掴んだら、クリップのドラッグは起きない。
pub(super) fn clip_zone(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    hit: &PressHit,
    claim: &mut PressClaim,
) {
    let (px, py) = (hit.px, hit.py);
    let fade = (!claim.splitter && !hit.shift && !hit.ctrl).then(|| FadeDrag::grab(LaneLayout::of(f), (px, py))).flatten();
    if fade.is_some() {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        state.fade_drag = fade;
        claim.session = true;
    } else if !claim.splitter
        && hit.in_lanes
        && let Some((hit_key, kind)) = clip_hit(
            &f.visible_tracks,
            &f.tops,
            f.view,
            f.lanes,
            px,
            py,
            f.style.resize_handle_px,
        )
    {
        // r.md #35: 旧実装はここに `(!shift || ctrl || resize)` gate があり、 Shift+press を
        // clip_drag から弾いて marquee (#75) に渡していた。 その marquee は 0 サイズ矩形では
        // 何も拾わないため **Shift+click が完全に無反応** になっていた。 gate を外して
        // Shift+press でも drag session を張り、 release の短 click 格下げ経路
        // (`clip_short_click_pos` が `(ctrl, shift)` を持ち回る) で範囲選択に解決する。
        // Shift+Move ドラッグは通常の移動、 Shift+resize は従来どおり time-stretch (#61)。
        // クリップの**ヘッダ帯 (ラベル帯) を掴んだときだけ移動**にする。
        // 本体 (波形 / MIDI 表示部) を掴んだら時間範囲のドラッグへ委譲し、
        // **Alt 付きならクリップ上のどこ (ヘッダ / 本体 / 端の resize ハンドル) でも範囲**
        // にする (Live と同じ、 `docs/plan_range_selection.md` §3.1)。 端も Alt で範囲に
        // 倒すのは、 短いクリップでは端ハンドルがクリップ幅の大半を占め、 Alt+ドラッグで
        // 範囲を引くのにズームが必須になるのを避けるため。 行が低くて本体が消えたら
        // クリップ全体がヘッダ = 常に移動になる (Live も unfold しないと
        // クリップ内の時間は選べない)。
        if f.pointer.modifiers.alt {
            return; // range_zone が拾う
        }
        if matches!(kind, ClipDragKind::Move) {
            let in_header = f
                .visible_tracks
                .iter()
                .enumerate()
                .find(|(_, t)| t.id == hit_key.track_id)
                .is_none_or(|(t_idx, t)| {
                    let row_h = effective_track_row_h(t, f.view.track_row_h);
                    let header_h = draw::clip_content_inset_top(f.style).min(row_h);
                    py < f.tops[t_idx] + header_h
                });
            if !in_header {
                return; // range_zone が拾う
            }
        }
        // 動かすのは**常に範囲** (`docs/plan_range_selection.md` §6)。「クリップを
        // 動かす」操作は無く、クリップ 1 つを選んだ状態は範囲がその占有区間と
        // 一致しているだけ。 掴んだクリップに範囲が掛かっていなければ、そのクリップの
        // 占有区間を範囲として扱う (release で選択もそこへ張り直る)。
        // Resize (端ハンドル) はクリップの窓そのものを変える操作なので、範囲では切らない ([`start_resize`])。
        // 掴んだクリップの**トラック行**に範囲が掛かっているときだけ、その範囲を採る。
        // オートメーションレーン行だけ掛かっている状態はクリップに関与しない。
        let live_range = f.time_selection.filter(|sel| {
            sel.has_lane(common::model::LaneRef::Track(hit_key.track_id))
                && clip_span(f, hit_key).is_some_and(|(s, e)| sel.intersects(s, e - s))
        });
        if matches!(kind, ClipDragKind::Move) {
            let (ra, rb) = match live_range {
                Some(sel) => (sel.start_beat, sel.end_beat),
                None => clip_span(f, hit_key).unwrap_or((0.0, 0.0)),
            };
            let tracks: Vec<u32> = match live_range {
                Some(sel) => sel.track_row_ids().collect(),
                None => vec![hit_key.track_id],
            };
            if start_range_move(ui, f, live_range, (ra, rb), &tracks, (px, py), (ArrangementClipRef::Track(hit_key), None)) {
                claim.session = true;
            }
            return;
        }
        claim.session |= start_resize(ui, f, hit_key, kind, (px, py));
    } else if !claim.splitter && hit.in_lanes && !f.pointer.modifiers.alt {
        group_bar(ui, f, (px, py), claim);
    }
}

/// クリップの端を掴む。選んでいるクリップの端なら、選んでいるクリップ全部の端を同じだけ引く (オートメーションクリップの
/// `automation_clip` と同じ)。掴んだクリップが無ければ `false`。
fn start_resize(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, grabbed: ClipKey, kind: ClipDragKind, pos: (f32, f32)) -> bool {
    let selected: HashSet<ClipKey> = f.selected_clips.iter().copied().collect();
    let together = |key: ClipKey| key == grabbed || (selected.contains(&grabbed) && selected.contains(&key));
    let (mut anchors, mut hidden): (Vec<ClipDragAnchor>, Vec<ClipDragAnchor>) = (Vec::new(), Vec::new());
    for t in f.tracks {
        let row = f.visible_tracks.iter().position(|v| v.id == t.id);
        let clips = t.clips.iter().filter(|c| together(ClipKey { track_id: t.id, clip_id: c.id }));
        let mut of_track: Vec<ClipDragAnchor> = clips
            .map(|c| ClipDragAnchor {
                key: ClipKey { track_id: t.id, clip_id: c.id },
                start_beat: c.start_beat,
                len_beats: c.len_beats,
                track_index: row.unwrap_or_default(),
                room: clip_drag::FREE_ROOM,
            })
            .collect();
        of_track.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        // 仲間どうしは、互いの手前で止まる。
        for i in 1..of_track.len() {
            let (end, next) = (of_track[i - 1].start_beat + of_track[i - 1].len_beats, of_track[i].start_beat);
            of_track[i - 1].room.1 = next.max(end);
            of_track[i].room.0 = end.min(next);
        }
        if row.is_some() { &mut anchors } else { &mut hidden }.extend(of_track);
    }
    let Some(at) = anchors.iter().position(|a| a.key == grabbed) else { return false };
    anchors.swap(0, at);
    let move_range = (anchors[0].start_beat, anchors[0].start_beat + anchors[0].len_beats);
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    state.clip_drag = Some(ClipDragSession {
        kind,
        anchor_mouse: pos,
        last_mouse: pos,
        last_alt: f.pointer.modifiers.alt,
        last_ctrl: f.pointer.modifiers.ctrl,
        last_shift: f.pointer.modifiers.shift,
        move_range,
        from_time_selection: false,
        anchors,
        track_rows: Vec::new(),
        automation_anchors: Vec::new(),
        grabbed: ArrangementClipRef::Track(grabbed),
        group: None,
        hidden_tracks: Vec::new(),
        hidden,
    });
    true
}

/// グループの行の帯を掴む。いまの範囲が塊の全部に掛かっているか、範囲の中を掴んだなら、その範囲を動かす。
fn group_bar(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, pos: (f32, f32), claim: &mut PressClaim) {
    // 帯の上に開いたメニューの項目を押しても、下の帯は掴まない (`range_zone` と同じ)。
    if ui.has_open_popups() {
        return;
    }
    let Some(block) = group_bars::block_at(f, pos) else { return };
    let beat = px_to_beat(pos.0, f.lanes.x, f.lanes.w, f.view);
    let live_range = f.time_selection.filter(|sel| block.is_carried_by(sel, beat));
    let (range, tracks) = match live_range {
        Some(sel) => ((sel.start_beat, sel.end_beat), sel.track_row_ids().collect()),
        None => (block.span, block.tracks()),
    };
    // 行き先の基準は一番上の子 (セッションビューのまとめセルと同じ)。
    let grabbed = (ArrangementClipRef::Track(block.clips[0]), Some(block.group));
    claim.session |= start_range_move(ui, f, live_range, range, &tracks, pos, grabbed);
}

/// **範囲移動の drag session を張る唯一の口** (`docs/plan_range_selection.md` §6)。
///
/// MIDI / audio クリップのヘッダと、範囲に入っている automation クリップの名前帯の
/// **両方**がここへ来る — 動かすのは常に範囲 `[ra, rb)` × `tracks` (+ そこに掛かる
/// automation lane) で、どこを掴んだか (`grabbed`) は、短 click の格下げ先と、行き先を決める
/// 基準の行にだけ効く。 ゴーストは「確定後に動くもの」 そのもの = 範囲で切ったクリップ断片
/// (トラック行) と automation クリップ断片 (明示 lane 行 + 追従 lane) を積む。
///
/// 動くものが 1 つも無ければ session を張らず `false`。
#[allow(clippy::too_many_arguments)]
fn start_range_move(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    live_range: Option<&common::model::TimeSelection>,
    (ra, rb): (f64, f64),
    tracks: &[u32],
    (px, py): (f32, f32),
    (grabbed, group): (ArrangementClipRef, Option<u32>),
) -> bool {
    let mut anchors: Vec<ClipDragAnchor> = Vec::new();
    let mut track_rows: Vec<(u32, usize)> = Vec::new();
    let (mut hidden_tracks, mut hidden): (Vec<u32>, Vec<ClipDragAnchor>) = (Vec::new(), Vec::new());
    let shown: HashSet<u32> = f.visible_tracks.iter().map(|t| t.id).collect();
    let rows = f.visible_tracks.iter().enumerate().map(|(i, t)| (Some(i), t));
    let rows = rows.chain(f.tracks.iter().filter(|t| !shown.contains(&t.id)).map(|t| (None, t)));
    for (row, t) in rows.filter(|(_, t)| tracks.contains(&t.id)) {
        let anchors = if let Some(i) = row {
            track_rows.push((t.id, i));
            &mut anchors
        } else {
            hidden_tracks.push(t.id);
            &mut hidden
        };
        for c in &t.clips {
            let (s, e) = (c.start_beat, c.start_beat + c.len_beats);
            let (cs, ce) = (s.max(ra), e.min(rb));
            if common::model::at_or_after(cs, ce) {
                continue;
            }
            anchors.push(ClipDragAnchor {
                key: ClipKey { track_id: t.id, clip_id: c.id },
                start_beat: cs,
                len_beats: ce - cs,
                track_index: row.unwrap_or_default(),
                room: clip_drag::FREE_ROOM,
            });
        }
    }
    let automation_anchors = collect_automation_anchors(f, live_range, tracks, (ra, rb));
    if anchors.is_empty() && hidden.is_empty() && automation_anchors.is_empty() {
        return false;
    }
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    state.clip_drag = Some(ClipDragSession {
        kind: ClipDragKind::Move,
        anchor_mouse: (px, py),
        last_mouse: (px, py),
        last_alt: f.pointer.modifiers.alt,
        last_ctrl: f.pointer.modifiers.ctrl,
        last_shift: f.pointer.modifiers.shift,
        move_range: (ra, rb),
        from_time_selection: live_range.is_some(),
        anchors,
        track_rows,
        automation_anchors,
        grabbed,
        group,
        hidden_tracks,
        hidden,
    });
    true
}

/// 範囲移動で一緒に動く automation クリップの断片 (`AutomationDragAnchor`)。
///
/// commit (`move_time_range` / `copy_time_range`) と同じ 2 系統を積む:
/// 1. 範囲に**明示的に入っている lane 行** (`LaneRef::Automation`) — 縦移動でも横だけ動く。
/// 2. **追従** (`automation_follows_clips`) — `tracks` の全 lane (閉じている lane も)。
///    同じトラックへ置くときだけ動くので `follow = true` で区別する。
///
/// 同じ lane を二度積まない (commit 側の `shifted` と同じ規約)。
fn collect_automation_anchors(
    f: &ArrangementFrame<'_>,
    live_range: Option<&common::model::TimeSelection>,
    tracks: &[u32],
    (ra, rb): (f64, f64),
) -> Vec<AutomationDragAnchor> {
    let mut out: Vec<AutomationDragAnchor> = Vec::new();
    let mut done: Vec<common::model::AutomationLaneKey> = Vec::new();
    let mut push_lane = |key: common::model::AutomationLaneKey, follow: bool| {
        if done.contains(&key) {
            return;
        }
        done.push(key);
        let Some(lane) = f
            .visible_tracks
            .iter()
            .chain(f.tracks)
            .find(|t| t.id == key.track)
            .and_then(|t| t.automation_lanes.iter().find(|l| l.id == key.lane))
        else {
            return;
        };
        for c in &lane.clips {
            let (s, e) = (c.start_beat, c.start_beat + c.len_beats);
            let (cs, ce) = (s.max(ra), e.min(rb));
            if common::model::at_or_after(cs, ce) {
                continue;
            }
            out.push(AutomationDragAnchor {
                key: AutomationClipKey { track: key.track, lane: key.lane, clip: c.id },
                start_beat: cs,
                len_beats: ce - cs,
                follow,
            });
        }
    };
    if let Some(sel) = live_range {
        for lane in &sel.lanes {
            if let common::model::LaneRef::Automation(key) = lane {
                push_lane(*key, false);
            }
        }
    }
    if f.view.automation_follows_clips {
        for t in f.visible_tracks.iter().filter(|t| tracks.contains(&t.id)) {
            for l in &t.automation_lanes {
                push_lane(common::model::AutomationLaneKey { track: t.id, lane: l.id }, true);
            }
        }
    }
    out
}

/// automation 系。
/// 内部で `point` → `segment_bend` → `automation_clip` を
/// **この順**で呼ぶ (優先順位そのもの)。
pub(super) fn automation(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    hit: &PressHit,
    claim: &mut PressClaim,
    actions: &mut PressActions,
) {
    point(ui, f, hit, claim, actions);
    segment_bend(ui, f, hit, claim);
    automation_clip(ui, f, hit, claim);
}

/// M14 Phase 63n-8 (#033): point press は **Shift / Ctrl 修飾も accept** (release 時 短 click
/// 化で toggle / replace を判定する)。 旧 Phase 63n-2 は `!shift && !ctrl` で除外していたが、
/// それだと Shift+click on point が何の session も起動せず toggle が発火しない bug を持っていた。
/// Shift+click on point は drag>=4px なら通常 move (= MoveAutomationPoints、 modifier 無視で
/// pressed が selection に含まれていれば multi)、 短 click なら toggle。 Ctrl 同様。
///
/// r.md #73: **点に当たった時点で `claim.point` を立てる** (旧実装は drag session を
/// 起動したときだけ立てていた)。 Alt+クリック (削除) は drag session を張らないので、
/// 旧述語では「点の削除」と後続の press (区間 bend / automation clip) が同フレームで
/// 両方走ってしまう。 seed は据え置きで立てる条件だけを広げるので、 ゲートは単調に
/// 強くなる方向にしか動かない (r.md #77 の等価性の根拠を壊さない)。
fn point(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    hit: &PressHit,
    claim: &mut PressClaim,
    actions: &mut PressActions,
) {
    let (px, py) = (hit.px, hit.py);
    if claim.splitter || !hit.in_lanes {
        return;
    }
    let Some(point) = LaneLayout::of(f).point_at((px, py), f.selected_automation_points) else {
        return;
    };
    // 当たった時点で「point 層がこの押下を消費した」。 以降の分岐 (区間 bend /
    // automation clip) はこれを読む。
    claim.point = true;
    if f.pointer.modifiers.alt {
        // Alt + click on point → 即時に消す (commit-by-release なし)。
        actions.delete_point = Some(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::DeleteAutomationPoints { points: vec![point] });
        }));
        return;
    }
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    state.automation_point_drag = Some(PointDrag::grab(point, (px, py), f.pointer.modifiers));
    claim.session = true;
}

/// r.md #73: Alt + レーン本体の線 → 区間の曲げ (bend) session。
///
/// 優先順位は point (半径 2 倍) の **後**、automation clip の **前**。 point が先に効くので
/// Alt+クリック (点の削除) と共存する。 押しただけでは何も変わらず、上下に動かすと曲がる ([`curve::Bend`])。 commit は release で 1 回だけ (undo 1 段)。
fn segment_bend(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    hit: &PressHit,
    claim: &mut PressClaim,
) {
    let (px, py) = (hit.px, hit.py);
    if !(!claim.splitter
        && !claim.point
        && !claim.session
        && hit.in_lanes
        && f.pointer.modifiers.alt
        && !hit.shift
        && !hit.ctrl)
    {
        return;
    }
    let Some(segment) = LaneLayout::of(f).segment_at((px, py)) else {
        return;
    };
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    state.automation_segment_bend = Some(segment);
    claim.session = true;
}

/// M14 Phase 63n-3 (#028) / daw_01 #071: lane body 内 automation clip の press 振り分け。
/// priority: **point hit / 区間 bend より低い** (= 上の 2 ブロックが消費していたら skip)。
/// #071 で Shift / Ctrl 修飾でも起動する (= MIDI clip drag と完全対称、 release で短 click
/// を modifier 別 (plain=単一置換 / Shift・Ctrl=選択足し引き) に demote)。 automation lane では
/// marquee (`!press_in_automation_lane`) は走らないので Shift を温存する必要はない。
/// 掴んだ clip が選択集合に含まれていれば選択中の全 clip を一括 move / resize する (MIDI clip と同 idiom)。
///
/// r.md #109: 掴む場所の規約は **MIDI / audio clip (`clip_zone`) と完全に同じ** —
/// 名前帯 = 移動、 本体 = 時間範囲 (`range_zone` へ落とす)、 端 = リサイズ、
/// **押した瞬間の Alt 付きならどこでも範囲** (`docs/plan_range_selection.md` §3.1)。
/// ドラッグ中の Alt = スナップ切替は `last_alt` の continuation 更新 (`drag.rs`) で
/// 従来どおり効く。 旧実装は Alt+press を「スナップ無効の移動」として先取りし、
/// 本体もどこを掴んでも移動だったので、 オートメーションレーンではクリップの上で
/// 範囲を引く手段が無かった。 線の上の Alt+drag は 1 段上の `segment_bend` が
/// 先勝する (`!claim.session`)、 点は `automation_point` が先勝する (`!claim.point`)。
fn automation_clip(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    hit: &PressHit,
    claim: &mut PressClaim,
) {
    let pos = (hit.px, hit.py);
    if claim.splitter || claim.point || claim.session || !hit.in_lanes {
        return;
    }
    let layout = LaneLayout::of(f);
    let Some((body, clip, kind)) = layout.clip_zone_at(pos, f.style.resize_handle_px) else {
        return;
    };
    // Alt と、本体 (名前帯の下) は範囲 (range_zone が拾う)。
    let moving = matches!(kind, ClipDragKind::Move);
    if f.pointer.modifiers.alt || (moving && !automation_clip_in_header(body.clip_rect(clip), pos.1, f.style)) {
        return;
    }
    let key = body.clip_key(clip);
    // 掴んだ automation クリップに**範囲が掛かっている** (= その lane 行が範囲に入り、
    // 区間が交差する) なら、動かすのは範囲 (`docs/plan_range_selection.md` §6) —
    // MIDI / audio クリップのヘッダと同じ `start_range_move` へ。 範囲の中のトラック
    // クリップと automation クリップが全部一緒に動く。
    //
    // 範囲がちょうどこのクリップ 1 つのとき (クリックで選んだ・いま置いたばかり) は、単独の drag のまま。
    // そのほうがレーンを跨いで運べる。
    let lane = common::model::LaneRef::Automation(body.key());
    let only_this = |sel: &common::model::TimeSelection| {
        sel.lanes == [lane]
            && (sel.start_beat - clip.start_beat).abs() < 1e-6
            && (sel.len_beats() - clip.len_beats).abs() < 1e-6
    };
    if moving
        && let Some(sel) = f.time_selection
        && sel.has_lane(lane)
        && sel.intersects(clip.start_beat, clip.len_beats)
        && !only_this(sel)
    {
        let tracks: Vec<u32> = sel.track_row_ids().collect();
        let range = (sel.start_beat, sel.end_beat);
        claim.session |= start_range_move(ui, f, Some(sel), range, &tracks, pos, (ArrangementClipRef::Lane(key), None));
        return;
    }
    // #071: 掴んだ clip が選択集合に含まれていれば選択中の全 clip を一括で。
    let anchor = |key: AutomationClipKey| {
        let (_, clip) = layout.clip(key)?;
        Some(AutomationClipDragAnchor { key, start_beat: clip.start_beat, len_beats: clip.len_beats })
    };
    let selected = f.selected_automation_clips;
    let others = if selected.contains(&key) { selected } else { &[] };
    let session = AutomationClipDragSession {
        kind,
        grabbed: AutomationClipDragAnchor { key, start_beat: clip.start_beat, len_beats: clip.len_beats },
        others: others.iter().filter(|k| **k != key).filter_map(|k| anchor(*k)).collect(),
        anchor_mouse: pos,
        last_mouse: pos,
        last_alt: false,
        last_ctrl: f.pointer.modifiers.ctrl,
        last_shift: f.pointer.modifiers.shift,
    };
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    state.automation_clip_drag = Some(session);
    claim.session = true;
}

/// **時間範囲のドラッグ開始** (`docs/plan_range_selection.md` §3.1)。
///
/// press 分岐の **最後**に呼ぶ — ここまでで誰も session を張らなかった press
/// (= 空きレーン / クリップの本体 / Alt+クリップ (ヘッダ・端含む) / 空きオートメーションレーン /
/// オートメーションクリップの本体・Alt+オートメーションクリップ) がすべて範囲になる。
/// 旧・矩形選択 (marquee) と投げ縄 (lasso) を置き換えた 1 本。
pub(super) fn range_zone(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    hit: &PressHit,
    claim: &mut PressClaim,
) {
    if claim.splitter || claim.session || claim.point || !hit.in_lanes {
        return;
    }
    // popup (コンテキストメニュー等) が開いている間は背景の press を拾わない。
    // context menu は `capture_input == false` で背景 pointer を mask しないので、
    // item の click が下の arrangement にも届き、範囲が張り直されて選択が消える
    // (`feedback_popup_click_leaks_to_background`)。
    if ui.has_open_popups() {
        return;
    }
    let anchor_beat = px_to_beat(hit.px, f.lanes.x, f.lanes.w, f.view);
    let press_alt = f.pointer.modifiers.alt;
    // **既にある範囲の内側でも新しく引き直す** (Live と同じ) — 素材を動かすのは
    // クリップの**ヘッダ**を掴んだときだけ。 ヘッダ以外はどこも「範囲を引き直す」。
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    state.range_drag = Some(RangeDragSession {
        anchor_beat,
        anchor_y: hit.py,
        last_mouse: (hit.px, hit.py),
        last_alt: press_alt,
    });
    claim.session = true;
}
