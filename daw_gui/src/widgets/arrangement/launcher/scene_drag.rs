//! シーン見出しのドラッグ。帯の中で離せば列の並べ替え、アレンジの上で離せば列のセルを全部まとめて置く。
//!
//! ドラッグ中の見た目 ([`overlay`]) と確定 ([`commit`]) は、落とし先 ([`drop_of`]) も置き方 ([`scene_runs`]) も
//! 同じ 1 本を通る — 見えているとおりに落ちる。

use super::build::arrangement_row_key;
use super::draw::{ghost_style, push_lane_ghosts};
use super::*;

use crate::handler::launcher_scene_drop::{SceneCellRun, scene_runs};

/// 見出しを今の位置で離したら起きること。
#[derive(Clone, Copy, Debug)]
enum SceneDrop {
    /// 動かしていない = 列の選択。
    Click,
    /// 列の並べ替え (着地する表示 index)。
    Reorder(u32),
    /// アレンジへ置く (開始拍、スナップ済み)。
    Arranger(f64),
    /// 何も起きない (アレンジの右か下 / 帯を畳んでいるときの、アレンジより左)。
    Nowhere,
}

fn drop_of(f: &ArrangementFrame<'_>, sd: &SceneDragSession) -> SceneDrop {
    let (x, y) = sd.last_mouse;
    let (dx, dy) = (x - sd.anchor_mouse.0, y - sd.anchor_mouse.1);
    // 押しただけで見た目を出すと「出ているのに離しても動かない」に見えるので、確定と同じ閾値を通す。
    if (dx * dx + dy * dy).sqrt() < REORDER_DRAG_THRESHOLD_PX {
        return SceneDrop::Click;
    }
    if x < f.lanes.x || !layout::arranger_shown(f) {
        return if f.launcher.collapsed { SceneDrop::Nowhere } else { SceneDrop::Reorder(drop_scene_index(f, x)) };
    }
    // 置く行はセルが決めるので、縦はどこでもよい。見出しからまっすぐ右へ引くと、最初に入るのはルーラーの上。
    let arranger = Rect { y: f.rect.y, h: f.rect.h, ..f.lanes };
    if arranger.contains(x, y) {
        SceneDrop::Arranger(release::arranger_drop_beat(f, x, sd.last_alt))
    } else {
        SceneDrop::Nowhere
    }
}

/// 並べ替えの落とし先 (表示 index)。
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn drop_scene_index(f: &ArrangementFrame<'_>, x: f32) -> u32 {
    let l = &f.launcher;
    // 列の**中心**を境に着地先を決める (中心より右なら 1 つ右の列)。
    // `Song::move_scene` は remove → insert なので、指標線を「列の左端」に出す
    // だけだと右方向のドラッグで 1 列ずれて着地する。
    let rel = ((x - l.grid.x) / l.col_w.max(1.0) + l.scroll_scene).max(0.0);
    let last = f.launcher_view.scenes.len().saturating_sub(1);
    ((rel + 0.5).floor() as u32).min(last as u32)
}

/// release の確定。
pub(super) fn commit(f: &ArrangementFrame<'_>, sd: &SceneDragSession, response: &mut ArrangementResponse) {
    let scene_id = sd.scene_id;
    let intent = match drop_of(f, sd) {
        // 短クリックは **列の選択**に格下げ (セル本体の drag と同じ demote)。
        SceneDrop::Click => LauncherIntent::SelectScene {
            scene_id,
            additive: sd.last_ctrl && !sd.last_shift,
            range: sd.last_shift,
        },
        SceneDrop::Reorder(to_index) if to_index != sd.anchor_index => {
            LauncherIntent::ReorderScene { scene_id, to_index }
        }
        SceneDrop::Arranger(to_start_beat) => LauncherIntent::DropSceneToArranger {
            scene_id,
            to_start_beat,
            mode: ClipCopyMode::from_modifiers(sd.last_ctrl, sd.last_shift),
        },
        SceneDrop::Reorder(_) | SceneDrop::Nowhere => return,
    };
    response.launcher.intents.push(intent);
}

/// ドラッグ中の見た目: 並べ替えなら着地する列の縦線、アレンジの上なら置かれるクリップのゴースト。
pub(super) fn overlay(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    song: &common::model::Song,
    sd: &SceneDragSession,
) {
    match drop_of(f, sd) {
        SceneDrop::Click | SceneDrop::Nowhere => {}
        SceneDrop::Reorder(to) => reorder_line(hctx, f, to),
        SceneDrop::Arranger(start) => {
            let (fill, border) = ghost_style(f, ClipCopyMode::from_modifiers(sd.last_ctrl, sd.last_shift));
            let (shown, hidden) = lane_ghosts(f, &scene_runs(song, sd.scene_id, start), start);
            push_lane_ghosts(hctx, f, shown.into_iter(), (fill, border));
            // 見えない行に置かれる分は枠だけ (塗ると、その行にクリップが置かれるように見える)。
            push_lane_ghosts(hctx, f, hidden.into_iter(), (Color::TRANSPARENT, border));
        }
    }
}

/// 着地する列の左端の縦線。その列が横スクロールの外なら、近い側の端に出す。
fn reorder_line(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>, to: u32) {
    let l = &f.launcher;
    let w = f.style.reorder_drop_indicator_h;
    let x = l.col_x(to as usize).clamp(l.grid.x, l.grid.x + l.grid.w);
    push_filled_rect(hctx, Rect { x: x - w * 0.5, y: l.head.y, w, h: l.pane.h }, f.style.reorder_drop_indicator);
}

/// ゴースト 1 つの `(行, 開始拍, 長さ)`。
type Ghost = (ArrangementRow, f64, f64);

/// `start` 拍へ落としたときのゴーストを `(見えている行の分, 見えない行の分)` で返す。見えない行 (畳んだグループの中 /
/// 隠したレーン) の分は、見えているいちばん近い行に 1 つにまとめる。
fn lane_ghosts(f: &ArrangementFrame<'_>, runs: &[SceneCellRun], start: f64) -> (Vec<Ghost>, Vec<Ghost>) {
    let mut shown: Vec<Ghost> = Vec::new();
    let mut hidden: Vec<Ghost> = Vec::new();
    for run in runs {
        let row = run.cell.row();
        if let Some(row) = visible_row(f, arrangement_row_key(row)) {
            shown.extend(run.spans.iter().map(|&(at, len)| (row, at, len)));
        } else if let Some(near) = nearest_visible_row(f, row.track_id()) {
            let len = run.spans.last().map_or(0.0, |(at, len)| at + len - start);
            match hidden.iter_mut().find(|(r, ..)| r.key == near.key) {
                Some((.., longest)) => *longest = longest.max(len),
                None => hidden.push((near, start, len)),
            }
        }
    }
    (shown, hidden)
}

fn visible_row(f: &ArrangementFrame<'_>, key: ArrangementRowKey) -> Option<ArrangementRow> {
    f.rows.iter().find(|r| r.key == key).copied()
}

/// トラックの行。畳まれて見えなければ、見えているいちばん近い親グループの行。
fn nearest_visible_row(f: &ArrangementFrame<'_>, track_id: u32) -> Option<ArrangementRow> {
    let parent = |id: &u32| f.tracks.iter().find(|t| t.id == *id).and_then(|t| t.parent_id);
    std::iter::successors(Some(track_id), parent)
        .take(64)
        .find_map(|id| visible_row(f, ArrangementRowKey::Track(id)))
}
