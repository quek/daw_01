//! シーン見出しのドラッグ。帯の中で離せば列の並べ替え、アレンジの上で離せば列のセルを全部まとめて置く。
//!
//! ドラッグ中の見た目 ([`overlay`]) と確定 ([`commit`]) は、落とし先 ([`drop_of`]) も置き方 ([`scene_runs`]) も
//! 同じ 1 本を通る — 見えているとおりに落ちる。

use super::build::arrangement_row_key;
use super::carry::ghost_style;
use super::draw::push_lane_ghosts;
use super::*;

use crate::handler::launcher_scene_drop::{SceneCellRun, scene_runs};

/// 見出しを今の位置で離したら起きること。
#[derive(Clone, Copy, Debug)]
enum SceneDrop {
    /// 動かしていない = 列の選択。
    Click,
    /// 列の並べ替え (入る境目、[`scene_head::reorder_gap`])。
    Reorder(u32),
    /// アレンジへ置く (開始拍、スナップ済み)。
    Arranger(f64),
    /// この面では何も起きない (アレンジの右か下 / 帯を畳んでいるときの、アレンジより左 / 浮かぶ窓の上)。Mixer の上なら
    /// Mixer が並べ替える。
    Nowhere,
}

fn drop_of(f: &ArrangementFrame<'_>, sd: &SceneDragSession) -> SceneDrop {
    if !sd.moved() {
        // Mixer で掴んだものは Mixer が選ぶ。
        return if sd.grip.pane == LauncherPane::Band { SceneDrop::Click } else { SceneDrop::Nowhere };
    }
    let Some((x, y)) = sd.grip.at().filter(|_| !sd.grip.over_mixer) else {
        return SceneDrop::Nowhere;
    };
    // Mixer から運んできたものは、帯の外 (ヘッダ / インスペクタ) では並べ替えない。
    if sd.grip.pane == LauncherPane::Mixer && !f.launcher.pane.contains(x, y) && !f.lanes_column().contains(x, y) {
        return SceneDrop::Nowhere;
    }
    if x < f.lanes.x || !layout::arranger_shown(f) {
        return if f.launcher.collapsed { SceneDrop::Nowhere } else { SceneDrop::Reorder(drop_gap(f, x)) };
    }
    arranger_start(f, &sd.grip).map_or(SceneDrop::Nowhere, SceneDrop::Arranger)
}

/// 列かまとめセルを今の位置で離したときに、アレンジへ置く開始拍 (スナップ済み)。アレンジの上でなければ `None`。
///
/// 置く行はセルが決めるので、縦はどこでもよい。見出しからまっすぐ右へ引くと、最初に入るのはルーラーの上。
pub(super) fn arranger_start(f: &ArrangementFrame<'_>, grip: &carry::Grip) -> Option<f64> {
    let (x, y) = grip.at().filter(|_| !grip.over_mixer)?;
    (layout::arranger_shown(f) && f.lanes_column().contains(x, y))
        .then(|| release::arranger_drop_beat(f, x, grip.modifiers().alt))
}

/// 並べ替えの落とし先 (列の境目)。
fn drop_gap(f: &ArrangementFrame<'_>, x: f32) -> u32 {
    let l = &f.launcher;
    scene_head::reorder_gap(x - l.grid.x, l.grid.w, l.col_w, l.scroll_scene, f.launcher_view.scenes.len())
}

/// release の確定。
pub(super) fn commit(f: &ArrangementFrame<'_>, sd: &SceneDragSession, response: &mut ArrangementResponse) {
    let scene_id = sd.scene_id;
    let intent = match drop_of(f, sd) {
        // 短クリックは **列の選択**に格下げ (セル本体の drag と同じ demote)。
        SceneDrop::Click => LauncherIntent::SelectScene {
            scene_id,
            additive: sd.grip.modifiers().ctrl && !sd.grip.modifiers().shift,
            range: sd.grip.modifiers().shift,
        },
        SceneDrop::Reorder(gap) => {
            let Some(scene_ids) = sd.reorder(&f.launcher_view.scenes, gap) else { return };
            LauncherIntent::ReorderScenes { scene_ids, gap }
        }
        SceneDrop::Arranger(to_start_beat) => LauncherIntent::DropSceneToArranger {
            scene_id,
            group: None,
            to_start_beat,
            mode: sd.grip.mode(),
        },
        SceneDrop::Nowhere => return,
    };
    response.launcher.intents.push(intent);
}

/// ドラッグ中の見た目: 並べ替えなら入る境目の縦線、アレンジの上なら置かれるクリップのゴースト。
pub(super) fn overlay(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    song: &common::model::Song,
    sd: &SceneDragSession,
) {
    match drop_of(f, sd) {
        SceneDrop::Click | SceneDrop::Nowhere => {}
        SceneDrop::Reorder(gap) => reorder_line(hctx, f, gap),
        SceneDrop::Arranger(start) => {
            run_ghosts(hctx, f, &scene_runs(song, sd.scene_id, None, start), start, ghost_style(f.style, sd.grip.mode()));
        }
    }
}

/// `start` 拍へ落としたときに置かれるクリップのゴースト。
pub(super) fn run_ghosts(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    runs: &[SceneCellRun],
    start: f64,
    (fill, border): (Color, Color),
) {
    let (shown, hidden) = lane_ghosts(f, runs, start);
    push_lane_ghosts(hctx, f, shown.into_iter(), (fill, border));
    // 見えない行に置かれる分は枠だけ (塗ると、その行にクリップが置かれるように見える)。
    push_lane_ghosts(hctx, f, hidden.into_iter(), (Color::TRANSPARENT, border));
}

/// 入る境目の縦線。横スクロールの外なら、近い側の端に出す。
fn reorder_line(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>, gap: u32) {
    let l = &f.launcher;
    let w = f.style.reorder_drop_indicator_h;
    let x = l.col_x(gap as usize).clamp(l.grid.x, l.grid.x + l.grid.w);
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
