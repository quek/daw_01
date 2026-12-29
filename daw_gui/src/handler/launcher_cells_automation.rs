//! r.md #87 × `docs/plan_range_selection.md` §5: アレンジのクリップをセルへ運ぶとき、
//! 「オートメーションをクリップに追従」が ON なら、そのトラックのオートメーションレーンで
//! クリップの窓 `[start, end)` に掛かるオートメーションも、窓で切った形で同じ列の
//! レーン行のセルへ運ぶ (アレンジ内の移動 `AppData::move_time_range` と同じ選別規則)。
//!
//! レーン行のセルは 1 つのクリップしか持てず、セルのクリップは `start_beat = 0`
//! (撃った瞬間が原点、`Song::normalize_session` が正す) なので:
//! - 窓の中のクリップが 1 つで、窓とぴったり同じ範囲 → そのまま運ぶ。中身 (content) は
//!   共有したまま = アレンジ内の移動 / リンクコピーと同じ意味。
//! - それ以外 (窓の途中から始まる / 複数) → 窓の中で聞こえていた曲線を、窓全体を覆う 1 つの
//!   content に写す ([`merge_window`])。クリップの無い区間は、置く先のレーンの既定値。中身は新規なので、
//!   どのモードでも独立コピーになる (名前と色は、窓の中の最初のクリップのもの)。

use std::collections::HashMap;

use common::automation::curve_in_window;
use common::model::{
    AutomationClip, AutomationClipKey, AutomationContent, AutomationCurve, AutomationLaneKey,
    AutomationPoint, ClipContent, ClipWindow, ContentId, LaunchSettings, ParamRange, SessionAutomationClip, Song, at_or_after, same_span,
};

use super::launcher_cells::row_accepts_cells;
use crate::event_launcher::{LauncherCellKey, LauncherDropMode, LauncherRow};

/// トラック `track_id` のレーン (`skip` のほか) について、窓 `[start, end)` のオートメーションを列 `dest_scene` のレーン行セルへ
/// 運ぶ。
pub(super) fn carry_track_automation_to_cells(
    song: &mut Song,
    track_id: u32,
    window: (f64, f64),
    dest_scene: u32,
    mode: LauncherDropMode,
    skip: &[AutomationLaneKey],
) {
    let Some(track) = song.track_by_id(track_id) else { return };
    let lanes: Vec<_> = track.automation_lanes.iter().map(|l| AutomationLaneKey { track: track_id, lane: l.id }).collect();
    for lane in lanes {
        // セルを置けないレーン (テンポ / 拍子) は運ばない (`CreateCell` と同じ門番)。
        if skip.contains(&lane) || !row_accepts_cells(song, LauncherRow::Lane(lane)) {
            continue;
        }
        let pieces = lane_pieces(song, lane, window);
        if let Some(clip) = window_clip(song, lane, window, pieces) {
            put_lane_cell(song, (lane, window), (lane, dest_scene), clip, mode);
        }
    }
}

/// レーンの窓 `(start, end)` に掛かるクリップを、窓で切った片 (元は触らない)。開始拍の順。
pub(super) fn lane_pieces(song: &Song, lane: AutomationLaneKey, (start, end): (f64, f64)) -> Vec<AutomationClip> {
    if at_or_after(start, end) {
        return Vec::new();
    }
    let clips = song.automation_lane_by_key(lane.track, lane.lane).map_or(&[][..], |l| &l.clips);
    let mut pieces: Vec<AutomationClip> = clips.iter().filter_map(|c| c.piece(start, end)).collect();
    pieces.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    pieces
}

/// 窓 `(start, end)` の片 `pieces` ([`lane_pieces`]。中身は、もう `lane` の目盛) を、`lane` のセルに入れる 1 つのクリップにする。
/// 片が無ければ `None`。
pub(super) fn window_clip(
    song: &mut Song,
    lane: AutomationLaneKey,
    (start, end): (f64, f64),
    pieces: Vec<AutomationClip>,
) -> Option<AutomationClip> {
    let lane = song.automation_lane_by_key(lane.track, lane.lane)?;
    match pieces.as_slice() {
        [] => None,
        // 窓とぴったり同じ 1 つ: そのまま運ぶ (中身は共有)。
        [c] if same_span((c.start_beat, c.window_end()), (start, end)) => Some(c.clone()),
        // それ以外: 窓の中の曲線を、窓全体を覆う 1 つの content に畳む。
        many => {
            let range = common::automation::target_range(&lane.target, None);
            let content = merge_window(&song.clip_contents, many, (start, end), lane.default_value, range);
            let name = song.clip_content_names.get(&many[0].content_id).cloned().unwrap_or_default();
            let content_id = song.alloc_content(ClipContent::Automation(content), name);
            let color = many[0].color;
            Some(AutomationClip { start_beat: start, length_beats: end - start, content_id, color, ..AutomationClip::default() })
        }
    }
}

/// [`window_clip`] の `clip` を、行 `to` のシーン `scene` のセルに置く。`from` = 元のレーンと窓。`mode` の意味はクリップと
/// 同じ: `Move` は元をレーンから消す、`CopyLinked` は中身を共有、`CopyIndependent` は中身を分ける。
pub(super) fn put_lane_cell(
    song: &mut Song,
    (from, window): (AutomationLaneKey, (f64, f64)),
    (to, scene): (AutomationLaneKey, u32),
    clip: AutomationClip,
    mode: LauncherDropMode,
) -> Option<LauncherCellKey> {
    let lane = song.automation_lane_by_key_mut(to.track, to.lane)?;
    let id = lane.alloc_clip_id();
    let clip = AutomationClip { id, start_beat: 0.0, ..clip };
    lane.put_session_clip(SessionAutomationClip { scene_id: scene, clip, launch: LaunchSettings::default() });
    let made = AutomationClipKey { track: to.track, lane: to.lane, clip: id };
    match mode {
        LauncherDropMode::Move => {
            if let Some(lane) = song.automation_lane_by_key_mut(from.track, from.lane) {
                lane.carve_clip_range(window.0, window.1, None);
            }
        }
        LauncherDropMode::CopyIndependent => {
            song.unshare_automation_clip(made);
        }
        LauncherDropMode::CopyLinked => {}
    }
    Some(LauncherCellKey::Lane(made))
}

/// 窓 `[start, end)` の中で聞こえていた曲線を 1 つの content (窓の先頭 = 拍 0) に写す。
///
/// 各クリップの窓の中の線 ([`curve_in_window`]) を並べ、末尾にレーン既定値を Hold で置く。これでクリップ間の隙間は
/// アレンジと同じくレーン既定値になる。窓の外に出た点 (`content_offset_beats` で手前 / 奥へずれた点) へ向かう途中の
/// 線は、窓の端で切った形で残る。
fn merge_window(
    contents: &HashMap<ContentId, ClipContent>,
    sorted: &[AutomationClip],
    (start, end): (f64, f64),
    default_value: f64,
    range: ParamRange,
) -> AutomationContent {
    let mut out = AutomationContent::default();
    let push = |out: &mut AutomationContent, t: f64, value: f64, curve: AutomationCurve| {
        let id = out.alloc_point_id();
        out.points.push(AutomationPoint { id, time_beat: t, value, curve });
    };
    // 先頭のクリップが窓の途中から始まるなら、拍 0 に既定値を置く (`evaluate_clip` は
    // 最初の点より手前をその点の値に張り付けるので、置かないと手前がクリップの値になる)。
    if sorted.first().is_some_and(|c| !at_or_after(start, c.start_beat)) {
        push(&mut out, 0.0, default_value, AutomationCurve::Hold);
    }
    for c in sorted {
        let (c_start, c_end) = (c.start_beat.max(start), (c.start_beat + c.length_beats).min(end));
        let auto = match contents.get(&c.content_id) {
            Some(ClipContent::Automation(a)) if !a.points.is_empty() => a,
            // 中身が無いクリップはアレンジでもレーン既定値。
            _ => {
                push(&mut out, c_start - start, default_value, AutomationCurve::Hold);
                continue;
            }
        };
        let line = curve_in_window(auto, range, c.song_to_content_beat(c_start), c.song_to_content_beat(c_end));
        for (i, p) in line.into_iter().enumerate() {
            // 頭は、手前の隙間の値から一気に変わる。
            let curve = if i == 0 { AutomationCurve::Hold } else { p.curve };
            push(&mut out, c_start - start + p.time_beat, p.value, curve);
        }
        push(&mut out, c_end - start, default_value, AutomationCurve::Hold);
    }
    out
}
