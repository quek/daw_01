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
    /// シーン見出しの ▶。
    SceneLaunch(u32),
    /// シーン見出しの本体 (ドラッグで並べ替え / アレンジへ置く)。
    SceneBody { scene_id: u32, index: u32 },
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
        let btn = layout::head_launch_button_rect(Rect {
            x: head_cell.x + 3.0,
            w: (head_cell.w - 3.0).max(2.0),
            ..head_cell
        });
        // **押せる場所は列の実体の有無で変わらない** — プレースホルダ列も実体のある
        // 列と見た目がほぼ同じ (名前も ▶ も出る) ので、当たり判定だけ違うと
        // 「同じに見えるのに押した結果が違う」になる。
        //
        // 以前はプレースホルダの本体ぜんぶを `SceneLaunch(0)` (= 全行停止) に倒して
        // いた。列の空き部分をクリックしただけで全行が止まり、しかも `launch_scene` が
        // transport を回すので「止めるつもりで再生が始まる」という形で出ていた。
        if btn.contains(x, y) {
            return Some(Zone::SceneLaunch(scene_id));
        }
        if scene_id == 0 {
            // 実体の無い列は並び順も id も持たないので、掴めず選べない。
            // 列を足したいときは右クリックメニュー (「シーンを追加」) が担う。
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        return Some(Zone::SceneBody { scene_id, index: i as u32 });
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
    // ので運ぶ中身は無いが、**本体ぜんぶをボタンにすると子が鳴る列を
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

/// グループ行のまとめセルを **子行のセル**へ展開する。グループ以外はそのまま 1 件。
///
/// 空セルの子も含めて返すので、「子が全部空の列を撃つ = 子を全部止める」が
/// そのまま成立する (計画書 Q11 の空セル = 停止)。
#[must_use]
pub(super) fn expand_group_cells(
    tracks: &[ArrangementTrack],
    view: &LauncherView,
    cell: LauncherCellKey,
) -> Vec<LauncherCellKey> {
    let ArrangementRowKey::Track(group_id) = cell.row else {
        return vec![cell];
    };
    if !view.rows.get(&cell.row).is_some_and(|r| r.group) {
        return vec![cell];
    }
    let col = cell.scene_index as usize;
    tracks
        .iter()
        .filter(|t| is_group_descendant(tracks, t.id, group_id))
        .map(|t| layout::cell_key(view, ArrangementRowKey::Track(t.id), col))
        .collect()
}

/// `id` の祖先に `ancestor` が居るか (collapsed でも親子関係は残るので full list で辿る)。
#[must_use]
pub(super) fn is_group_descendant(
    tracks: &[ArrangementTrack],
    id: u32,
    ancestor: u32,
) -> bool {
    let mut cur = tracks.iter().find(|t| t.id == id).and_then(|t| t.parent_id);
    for _ in 0..64 {
        let Some(pid) = cur else { return false };
        if pid == ancestor {
            return true;
        }
        cur = tracks.iter().find(|t| t.id == pid).and_then(|t| t.parent_id);
    }
    false
}

/// press 振り分け本体。`claim.splitter` を立てたフレームは、以降の
/// clip / ruler / header / automation 分岐が丸ごと止まる (既存のゲートをそのまま使う)。
pub(crate) fn dispatch(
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
    // ▶ の外なら `cell_drag` が起動して選択がそのセルに置き換わる。
    // アレンジ側の同種の口 (`press_lanes::range_zone` / `press_header::dispatch` /
    // `release.rs` のクリップ短クリック) と同じガード。
    if claim.splitter || ui.has_open_popups() {
        return;
    }
    let Some(zone) = zone_at(f, hit.px, hit.py) else {
        return;
    };
    let (px, py) = (hit.px, hit.py);
    let ctrl = hit.ctrl;
    let shift = hit.shift;
    let alt = f.pointer.modifiers.alt;
    let launch_cells = match zone {
        Zone::CellLaunch(cell) => expand_group_cells(f.tracks, f.launcher_view, cell),
        _ => Vec::new(),
    };
    let pane_w = f.launcher.pane.w;
    let col_w = f.launcher.col_w;
    let selected = selected_cells(f);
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
        Zone::SceneLaunch(scene_id) => {
            s.pending_intents.push(LauncherIntent::LaunchScene { scene_id, pressed: true, immediate: alt });
            s.held_button = Some(LauncherButton::Scene(scene_id));
            claim.session = true;
        }
        Zone::SceneBody { scene_id, index } => {
            s.scene_drag = Some(SceneDragSession {
                scene_id,
                anchor_index: index,
                anchor_mouse: (px, py),
                last_mouse: (px, py),
                last_ctrl: ctrl,
                last_shift: shift,
                last_alt: alt,
            });
            claim.session = true;
        }
        Zone::CellLaunch(cell) => {
            // 記号 (▶ / ■ / まとめセルの ▶) は撃つ / 止めるだけのボタンで、選択 (= 焦点、焦点と選択は 1 つ) は
            // 動かさない — 中身のあるセルの ▶ と同じ。選んだセルを残したまま別の行を止められる。位置を選ぶのは
            // 記号の外の本体 (`Zone::CellBody`)。
            //
            // r.md #126: 空セルの ■ は「その行を止める」ボタン (`launcher_bridge` が
            // `Launch` を `StopRow` に倒す)。 Alt+click はそれを量子化抜きで今すぐ止める —
            // 即時性は `Launch` では運べないので、ここで直接 `StopRow` にする。 まとめセル
            // (グループ行) は子を撃つ操作なので対象外。
            let group = f.launcher_view.rows.get(&cell.row).is_some_and(|r| r.group);
            if alt && cell.is_empty() && !group {
                s.pending_intents.push(LauncherIntent::StopRow { row: cell.row, immediate: true });
            } else {
                for c in launch_cells {
                    s.pending_intents.push(LauncherIntent::Launch { cell: c, pressed: true, immediate: alt });
                }
            }
            s.held_button = Some(LauncherButton::Cell(cell));
            claim.session = true;
        }
        Zone::CellBody(cell) if cell.is_empty() => {
            // 空セルの本体には運ぶ実体が無いので drag は始めない。**位置を選ぶ**
            // (`launcher_bridge` が空セルの `SelectCell` を `SelectSlot` に倒す。焦点と選択は 1 つ) ので、
            // 矢印 / `Enter` の起点は押した場所に付いてくる。修飾はセルの click と同じ (Shift = 基点から
            // ここまでの範囲 / Ctrl = 選択を残したまま焦点だけここへ)。新規作成はダブルクリック。
            s.pending_intents.push(LauncherIntent::SelectCell {
                cell,
                additive: ctrl && !shift,
                range: shift,
            });
            claim.session = true;
        }
        Zone::CellBody(cell) => {
            // 掴んだセルが選択に含まれていれば選択全部を運ぶ (クリップの drag と同 idiom)。
            let cells = if selected.contains(&cell) { selected } else { vec![cell] };
            s.cell_drag = Some(CellDragSession {
                primary: cell,
                cells,
                anchor_mouse: (px, py),
                last_mouse: (px, py),
                last_ctrl: ctrl,
                last_shift: shift,
                last_alt: alt,
            });
            claim.session = true;
        }
    }
}

/// いま選択されているセル (このフレームの格子の上に居るものだけ)。
///
/// 照合先は **帯が自分で運んできた集合** ([`LauncherView::selected`]) 1 本
/// (`draw::is_cell_selected` と同じ)。
///
/// **走査順は (行の表示順, 列の表示 index) で決定的**。`LauncherView::rows` と
/// `LauncherRowView::cells` はどちらも `HashMap` なので、そこを走査順にすると
/// 運ぶセルの並びがフレームごとに変わる。この並びは `CellDragSession::cells` を通って
/// handler の `MoveCells` にそのまま渡り、**同じ行 / 列を通過する移動の適用順**を決める
/// ので、非決定だと「同じ操作なのにセルが消えたり残ったりする」形で出る。
/// 行を `f.rows` から引くので、畳んだグループの子など**このフレームの格子に居ない行**は
/// 自然に落ちる (どのみち `release::row_index` が `None` にして運べない)。
fn selected_cells(f: &ArrangementFrame<'_>) -> Vec<LauncherCellKey> {
    let mut out = Vec::new();
    for row in &f.rows {
        let Some(view) = f.launcher_view.rows.get(&row.key) else {
            continue;
        };
        for (index, scene) in f.launcher_view.scenes.iter().enumerate() {
            let Some(cell) = view.cells.get(&scene.id) else {
                continue;
            };
            #[allow(clippy::cast_possible_truncation)]
            let key = LauncherCellKey {
                row: row.key,
                scene_index: index as u32,
                scene_id: scene.id,
                clip_id: cell.clip_id,
            };
            let hit = key.model_key().is_some_and(|k| f.launcher_view.selected.contains(&k));
            if hit {
                out.push(key);
            }
        }
    }
    out
}

/// 帯のカーソル形状。`cursor::apply` の **後**に呼び、帯の上にいるときと、帯のものをドラッグしている間だけ
/// 上書きする (アレンジ側の判定を壊さない)。
pub(crate) fn cursor(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let (resizing, carrying) = {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        let s = &state.launcher;
        (s.pane_width_drag.is_some() || s.col_width_drag.is_some(), s.carrying())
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
        Some(Zone::CellBody(c)) if c.is_empty() => {}
        Some(Zone::SceneBody { .. } | Zone::CellBody(_)) => ui.set_cursor(CursorIcon::Move),
        _ => {}
    }
}
