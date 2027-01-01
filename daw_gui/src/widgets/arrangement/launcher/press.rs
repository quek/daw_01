//! ランチャー帯の press 振り分けと、帯の上のカーソル形状。
//!
//! `arrangement::press::dispatch` の `splitter` の**直後**に呼ばれる。帯はヘッダ /
//! ルーラー / アレンジのレーンと x が排他なので、既存の分岐と競合するのは
//! ヘッダ境界スプリッタ (arrangement 全高に張る) だけで、それは `claim.splitter` が
//! 先に立って弾いてくれる。
//!
//! **ここでは `Song` も engine も触らない。** 起きたことは
//! [`LauncherIntent`] として widget state に積み、`release::commit` が
//! `ArrangementResponse` へ移す (`PressActions` と同じ「借用が閉じてから出す」idiom)。

use super::*;

/// 帯の中でポインタが乗っているもの。press と cursor が共有する 1 本。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Zone {
    /// 帯の右端 (帯幅を変える)。
    PaneSplitter,
    /// シーン見出しの列境界 (列幅を変える)。掴んだ列の表示 index。
    ColSplitter(usize),
    /// 見出し行の停止列 (= 全行停止)。
    GlobalStop,
    /// 見出し行の返す列 (= 全行をアレンジへ)。
    GlobalReturn,
    /// シーン見出しの ▶ (実体の無い列は `scene_id == 0`)。
    SceneLaunch { scene_id: u32, index: u32 },
    /// シーン見出しの本体 (ドラッグで並べ替え / アレンジへ置く)。
    SceneBody { scene_id: u32 },
    /// 行の停止列。
    RowStop(ArrangementRowKey),
    /// 行の返す列。
    RowReturn(ArrangementRowKey),
    /// セルの ▶。
    CellLaunch(LauncherCellKey),
    /// セルの本体 (選択 + ドラッグ)。
    CellBody(LauncherCellKey),
}

/// 帯の当たり判定。**描画と同じ rect helper (`layout`) を通す**ので、押せる場所と
/// 見えている場所が構造的に一致する。
#[must_use]
pub(super) fn zone_at(f: &ArrangementFrame<'_>, x: f32, y: f32) -> Option<Zone> {
    if f.launcher.pane.w <= 0.0 {
        return None;
    }
    if layout::pane_splitter_at(f, x, y) {
        return Some(Zone::PaneSplitter);
    }
    if !f.launcher.pane.contains(x, y) {
        return None;
    }
    if f.launcher.collapsed {
        // 畳んだ帯には「アレンジへ返す」列しか無い (`draw::return_col_only` と同じ
        // 行の除外)。列が無い (= 全行アレンジ) なら幅 0 で `contains` が false。
        let l = &f.launcher;
        if !l.return_col.contains(x, y) {
            return None;
        }
        if y < l.head.y + l.head.h {
            return Some(Zone::GlobalReturn);
        }
        let row = layout::row_at_y(f, y)?;
        if row.key == ArrangementRowKey::Track(MASTER_TRACK_ID)
            || !f.launcher_view.rows.get(&row.key).is_some_and(|r| r.launchable)
        {
            return None;
        }
        return Some(Zone::RowReturn(row.key));
    }
    if let Some(i) = layout::col_splitter_at(f, x, y) {
        return Some(Zone::ColSplitter(i));
    }
    let l = &f.launcher;
    let in_head = y < l.head.y + l.head.h;
    if in_head {
        if l.stop_col.contains(x, y) {
            return Some(Zone::GlobalStop);
        }
        if l.return_col.contains(x, y) {
            return Some(Zone::GlobalReturn);
        }
        let i = l.col_index_at_x(x)?;
        // 実体の無い列 (= 空きプレースホルダ) は `scene_id = 0`。撃つと全行停止、
        // 並べ替えの対象にはならない (並び順を持たないため)。
        let scene_id = f.launcher_view.scenes.get(i).map_or(0, |s| s.id);
        let head_cell = Rect {
            x: l.col_x(i) + 1.0,
            y: l.scene_head.y + 1.0,
            w: (l.col_w - 2.0).max(2.0),
            h: (l.scene_head.h - 2.0).max(2.0),
        };
        #[allow(clippy::cast_possible_truncation)]
        let index = i as u32;
        // **押せる場所は列の実体の有無で変わらない** — プレースホルダ列も実体のある
        // 列と見た目がほぼ同じ (名前も ▶ も出る) ので、当たり判定だけ違うと
        // 「同じに見えるのに押した結果が違う」になる。
        //
        // 以前はプレースホルダの本体ぜんぶを `SceneLaunch(0)` (= 全行停止) に倒して
        // いた。列の空き部分をクリックしただけで全行が止まり、しかも `launch_scene` が
        // transport を回すので「止めるつもりで再生が始まる」という形で出ていた。
        if scene_head::launch_rect(head_cell).contains(x, y) {
            return Some(Zone::SceneLaunch { scene_id, index });
        }
        if scene_id == 0 {
            // 実体の無い列は並び順も id も持たないので、掴めず選べない。
            // 列を足したいときは右クリックメニュー (「シーンを追加」) が担う。
            return None;
        }
        return Some(Zone::SceneBody { scene_id });
    }
    let row = layout::row_at_y(f, y)?;
    // マスター行はクリップを持たないので、停止 / 返す / セルのどれも押せない
    // (描画側も同じ条件で何も出さない)。
    // マスター行と、ランチャーが握れない行 (テンポ / 拍子レーン) には
    // 押せるものが無い (`draw::grid_rows` が同じ条件で描画も飛ばす)。
    if row.key == ArrangementRowKey::Track(MASTER_TRACK_ID)
        || !f.launcher_view.rows.get(&row.key).is_some_and(|r| r.launchable)
    {
        return None;
    }
    if l.stop_col.contains(x, y) {
        return Some(Zone::RowStop(row.key));
    }
    if l.return_col.contains(x, y) {
        return Some(Zone::RowReturn(row.key));
    }
    let (key, rect) = layout::cell_at(f, x, y)?;
    // 空セルは **記号 (■ / ●) の上だけ**がボタン。中身のあるセルと同じ分割で、
    // 記号の外は「位置を選ぶだけ」の本体になる (Live / Bitwig の空スロットと同じ)。
    //
    // 以前は空セルの本体ぜんぶをボタンにしていたが、空スロットのボタンは
    // 「その行を止める」なので、**列の空きを掴もうとしただけで再生が止まる**。
    // 押せる場所を記号に限れば、止めたいときだけ止まる。
    //
    // グループ行の「まとめセル」 (`clip_id == 0` なので `is_empty`) も同じ分割。純粋な
    // グループトラックは自分のクリップを鳴らさない (`Song::track_is_pure_group`)
    // ので、運ぶのは受け持つ子のセル ([`carry::group_set`])。**本体ぜんぶをボタンにすると子が鳴る列を
    // 掴もうとしただけで再生が始まる** (空セル / シーン見出しで潰したのと同じ症状)。
    if key.is_empty() {
        return Some(if layout::launch_hit_rect(rect, f.style).contains(x, y) {
            Zone::CellLaunch(key)
        } else {
            Zone::CellBody(key)
        });
    }
    if layout::launch_hit_rect(rect, f.style).contains(x, y) {
        Some(Zone::CellLaunch(key))
    } else {
        Some(Zone::CellBody(key))
    }
}

/// press 振り分け本体。`claim.splitter` を立てたフレームは、以降の
/// clip / ruler / header / automation 分岐が丸ごと止まる (既存のゲートをそのまま使う)。
pub(crate) fn dispatch(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    hit: &PressHit,
    claim: &mut PressClaim,
) {
    // popup (コンテキストメニュー等) が開いている間は背景の press を拾わない。
    // daw-ui の context menu は `open_popup(.., modal = true)` だが
    // `capture_input == false` なので、背景の pointer をマスクするのは **anchor の中だけ**
    // (`Ui::pointer_blocked_by_modal_popup`)。メニューはポインタ位置から下へ開くので、
    // 項目は必ず anchor の外 = 帯の下の行のセルに重なる。ガードが無いと「削除」を
    // 選んだだけで無関係なセルが発火し (`ensure_transport_rolling` で再生まで始まる)、
    // ▶ の外なら掴み ([`carry`]) が起動して選択がそのセルに置き換わる。
    // アレンジ側の同種の口 (`press_lanes::range_zone` / `press_header::dispatch` /
    // `release.rs` のクリップ短クリック) と同じガード。
    if claim.splitter || ui.has_open_popups() {
        return;
    }
    let Some(zone) = zone_at(f, hit.px, hit.py) else {
        return;
    };
    let px = hit.px;
    let ctrl = hit.ctrl;
    let shift = hit.shift;
    let alt = f.pointer.modifiers.alt;
    let pane_w = f.launcher.pane.w;
    let col_w = f.launcher.col_w;
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    let s = &mut state.launcher;
    match zone {
        Zone::PaneSplitter => {
            s.pane_width_drag = Some(PaneWidthDragSession {
                anchor_pane_w: pane_w,
                anchor_layout: f.launcher_view.layout,
                anchor_mouse_x: px,
                last_emitted_w: pane_w,
            });
            claim.splitter = true;
        }
        Zone::ColSplitter(_) => {
            s.col_width_drag = Some(ColWidthDragSession {
                anchor_col_w: col_w,
                anchor_mouse_x: px,
                last_emitted_w: col_w,
            });
            claim.splitter = true;
        }
        Zone::GlobalStop => {
            // r.md #126: Alt+click = 量子化を待たず即時停止 (行の停止 / 空セルの ■ も同じ)。
            s.pending_intents.push(LauncherIntent::StopAllRows { immediate: alt });
            claim.session = true;
        }
        Zone::GlobalReturn => {
            s.pending_intents.push(LauncherIntent::SwitchAllToArranger);
            claim.session = true;
        }
        Zone::RowStop(row) => {
            s.pending_intents.push(LauncherIntent::StopRow { row, immediate: alt });
            claim.session = true;
        }
        Zone::RowReturn(row) => {
            s.pending_intents.push(LauncherIntent::SwitchRowToArranger(row));
            claim.session = true;
        }
        Zone::SceneLaunch { scene_id, index } => {
            s.pending_intents.push(LauncherIntent::LaunchScene { scene_id, scene_index: index, immediate: alt });
            s.held_button = Some(LauncherButton::Scene(index));
            claim.session = true;
        }
        Zone::SceneBody { scene_id } => {
            carry::grab_scene(app, ui, f.wid, LauncherPane::Band, scene_id);
            claim.session = true;
        }
        Zone::CellLaunch(cell) => {
            // 記号 (▶ / ■ / まとめセルの ▶) は撃つ / 止めるだけのボタンで、選択 (= 焦点、焦点と選択は 1 つ) は
            // 動かさない — 中身のあるセルの ▶ と同じ。選んだセルを残したまま別の行を止められる。位置を選ぶのは
            // 記号の外の本体 (`Zone::CellBody`)。
            // 何が起きるか (撃つ / 録る / 止める) は `AppData::press_slot`。Alt = 量子化を待たずに今すぐ。
            let intent = match cell.row {
                ArrangementRowKey::Track(group) if f.launcher_view.rows.get(&cell.row).is_some_and(|r| r.group.is_some()) => {
                    LauncherIntent::LaunchGroup { group, scene_id: cell.scene_id, scene_index: cell.scene_index, immediate: alt }
                }
                _ => LauncherIntent::Launch { cell, immediate: alt },
            };
            s.pending_intents.push(intent);
            s.held_button = Some(LauncherButton::Cell(cell));
            claim.session = true;
        }
        Zone::CellBody(cell) => {
            // まとめセルは、受け持つセルを運ぶ。
            let cells = if cell.is_empty() { carry::group_set(app.cur.song_doc.song(), cell) } else { grab_set(f, cell) };
            claim.session = true;
            if !cells.is_empty() {
                let size = ((col_w - 2.0).max(8.0), f.view.track_row_h.max(8.0) - 4.0);
                carry::grab(app, ui, carry::Grab { owner: f.wid, pane: LauncherPane::Band, primary: cell, cells, size });
                return;
            }
            // 空セルの本体には運ぶ実体が無いので drag は始めない。**位置を選ぶ**
            // (`launcher_bridge` が空セルの `SelectCell` を `SelectSlot` に倒す。焦点と選択は 1 つ) ので、
            // 矢印 / `Enter` の起点は押した場所に付いてくる。修飾はセルの click と同じ (Shift = 基点から
            // ここまでの範囲 / Ctrl = 選択を残したまま焦点だけここへ)。新規作成はダブルクリック。
            s.pending_intents.push(LauncherIntent::SelectCell {
                cell,
                additive: ctrl && !shift,
                range: shift,
            });
        }
    }
}

/// 帯で `cell` を掴んだときに運ぶセル ([`carry::grab_set`])。
fn grab_set(f: &ArrangementFrame<'_>, cell: LauncherCellKey) -> Vec<LauncherCellKey> {
    let view = f.launcher_view;
    let clip_at = |row, scene_id| Some(view.rows.get(&row)?.cells.get(&scene_id)?.clip_id);
    carry::grab_set(cell, f.rows.iter().map(|r| r.key), &view.scenes, clip_at, |k| view.selected.contains(&k))
}

/// 空のセル `cell` が、受け持つセルのあるまとめセルか。
fn group_has_cells(f: &ArrangementFrame<'_>, cell: LauncherCellKey) -> bool {
    let group = f.launcher_view.rows.get(&cell.row).and_then(|r| r.group.as_ref());
    group.and_then(|g| g.get(&cell.scene_id)).is_some_and(|c| !c.stripes.is_empty())
}

/// 帯のカーソル形状。`cursor::apply` の **後**に呼び、帯の上にいるときと、帯のものをドラッグしている間だけ
/// 上書きする (アレンジ側の判定を壊さない)。
pub(crate) fn cursor(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let carrying = carry::current(ui).is_some() || carry::current_scene(ui).is_some();
    let resizing = {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        let s = &state.launcher;
        s.pane_width_drag.is_some() || s.col_width_drag.is_some()
    };
    if resizing {
        ui.set_cursor(CursorIcon::EwResize);
        return;
    }
    // 運んでいる間は帯の外でも Move (形を要求しないフレームは既定の矢印に戻る)。
    if carrying {
        ui.set_cursor(CursorIcon::Move);
        return;
    }
    let Some((x, y)) = f.hover_pos else { return };
    match zone_at(f, x, y) {
        Some(Zone::PaneSplitter | Zone::ColSplitter(_)) => ui.set_cursor(CursorIcon::EwResize),
        // 空セルの本体は運ぶ実体が無い (焦点が動くだけ) ので Move を出さない。
        Some(Zone::CellBody(c)) if c.is_empty() && !group_has_cells(f, c) => {}
        Some(Zone::SceneBody { .. } | Zone::CellBody(_)) => ui.set_cursor(CursorIcon::Move),
        _ => {}
    }
}
