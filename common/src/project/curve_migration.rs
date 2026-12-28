//! v56: 曲線の式を変えたときの移行。
//!
//! v55 まで、オートメーションの区間は実単位 (Hz・振幅) の上を `u^(2^bend)` か 3 次 Bezier で、MSEG は
//! `u^(2^(-4·curve))` で進んだ。今はどちらも画面の目盛の上の弧 ([`crate::curve`])。いちばん近い弧を当て、1 本では
//! 離れすぎる線 (対数の目盛に置いた長い直線など) には、線の上に点を足して分ける。

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::automation::target_range;
use crate::curve::{MAX_BEND, arc, s_curve};
use crate::model::{AutomationLane, AutomationTarget, ClipContent, ContentId, GroupTransformParam, ParamRange, Song};

/// 元の線から離れてよい量 (区間で動く高さに対する比)。
const TOLERANCE: f64 = 0.02;
/// 同じ量の、テンポの線のもの。わずかな差も、線の途中の音の時刻をずらす。
const TEMPO_TOLERANCE: f64 = 0.005;
/// 1 区間を割っていく段数の上限 (弧は 2^3 = 8 本まで)。
const MAX_SPLITS: u32 = 3;
/// 直線とみなしてよい、直線からの離れ (同じ比)。
const STRAIGHT_ENOUGH: f64 = 0.005;
/// 高さと実単位が比例する目盛。割合だけを見るので、範囲はどれでも同じ。
const STRAIGHT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 1.0 };

#[derive(Clone, Copy, Deserialize)]
enum OldCurve {
    Hold,
    Linear,
    Bezier { tension: f64 },
    Exponential { bend: f64 },
}

impl OldCurve {
    /// 区間の `u` (0..=1) まで来たときの、実単位での進み。
    fn progress(self, u: f64) -> f64 {
        match self {
            Self::Hold | Self::Linear => u,
            Self::Bezier { tension } => {
                let sag = u * (1.0 - u) * (2.0 * u - 1.0);
                u + sag * if tension >= 0.0 { tension.min(1.0) } else { 2.0 * tension.max(-1.0) }
            }
            Self::Exponential { bend } => u.powf(bend.exp2()),
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
struct OldPoint {
    #[serde(default)]
    id: u32,
    time_beat: f64,
    value: f64,
    curve: OldCurve,
}

#[derive(Clone, Copy, Deserialize)]
struct OldMsegPoint {
    time: f64,
    value: f64,
    curve: f64,
}

/// 曲の JSON の曲線 (オートメーションの中身と MSEG) を今の形へ移す。
pub(super) fn migrate_curves(song: &mut Value) {
    let Some(song) = song.as_object_mut() else { return };
    for source in items(song.get_mut("mod_sources")) {
        if let Some(points) = source.pointer_mut("/kind/Mseg/points") {
            migrate_mseg(points);
        }
    }
    let mut uses = split_by_scale(song);
    let Some(contents) = song.get_mut("clip_contents").and_then(Value::as_object_mut) else { return };
    let mut copies = Vec::new();
    for (id, content) in contents.iter_mut().filter(|(_, c)| c.get("type").is_some_and(|t| t == "Automation")) {
        let mut uses = uses.remove(id).unwrap_or_default().into_iter();
        let own = uses.next().map_or(STRAIGHT, |(scale, _)| scale);
        for (scale, copy_id) in uses {
            let mut copy = content.clone();
            migrate_points(&mut copy, scale);
            copies.push((id.clone(), copy_id.to_string(), copy));
        }
        migrate_points(content, own);
    }
    for (_, id, copy) in &copies {
        contents.insert(id.clone(), copy.clone());
    }
    if let Some(names) = song.get_mut("clip_content_names").and_then(Value::as_object_mut) {
        for (original, id, _) in copies {
            if let Some(name) = names.get(&original).cloned() {
                names.insert(id, name);
            }
        }
    }
}

/// 中身の id → それを置いているレーンの目盛と、その目盛のレーンが使う中身の id (1 つめは元の id)。同じ中身を目盛の違う
/// レーンに置いていれば、当てる弧が違うので、2 つめからのクリップを新しい id へ付け替える。
fn split_by_scale(song: &mut Map<String, Value>) -> BTreeMap<String, Vec<(ParamRange, u64)>> {
    let used = song.get("clip_contents").and_then(Value::as_object).into_iter().flat_map(Map::keys);
    let mut next = song
        .get("ids")
        .and_then(|ids| ids.get("next_content_id"))
        .and_then(Value::as_u64)
        .into_iter()
        .chain(used.filter_map(|id| id.parse::<u64>().ok()).map(|id| id + 1))
        .max()
        .unwrap_or(1);
    let mut uses: BTreeMap<String, Vec<(ParamRange, u64)>> = BTreeMap::new();
    let mut assign = |lane: &mut Value| {
        let scale = lane.get("target").map_or(STRAIGHT, scale_of);
        let Some(lane) = lane.as_object_mut() else { return };
        for (list, clip_at) in [("clips", ""), ("session_clips", "/clip")] {
            for clip in items(lane.get_mut(list)).filter_map(|c| c.pointer_mut(clip_at)) {
                let Some(id) = clip.get("content_id").and_then(Value::as_u64) else { continue };
                let uses = uses.entry(id.to_string()).or_default();
                let own = uses.iter().find(|(s, _)| *s == scale).map(|(_, own)| *own).unwrap_or_else(|| {
                    let own = if uses.is_empty() { id } else { next };
                    next += u64::from(own != id);
                    uses.push((scale, own));
                    own
                });
                clip["content_id"] = own.into();
            }
        }
    };
    items(song.get_mut("song_lanes")).for_each(&mut assign);
    for track in items(song.get_mut("tracks")) {
        items(track.get_mut("automation_lanes")).for_each(&mut assign);
    }
    if let Some(ids) = song.entry("ids").or_insert_with(|| Value::Object(Map::new())).as_object_mut() {
        ids.insert("next_content_id".to_owned(), next.into());
    }
    uses
}

/// 対象の目盛。高さと実単位が比例するものは、テンポ ([`tempo`]) のほかはどれも [`STRAIGHT`]。
fn scale_of(target: &Value) -> ParamRange {
    match AutomationTarget::deserialize(target) {
        Ok(AutomationTarget::SongTempo) => tempo(),
        Ok(target) => Some(target_range(&target, None)).filter(|r| !r.is_even()).unwrap_or(STRAIGHT),
        Err(_) => STRAIGHT,
    }
}

fn tempo() -> ParamRange {
    target_range(&AutomationTarget::SongTempo, None)
}

/// 点を、目盛 `scale` のレーンで元と同じに動くものへ。読めない形には触らない (この後の deserialize が理由を出す)。
fn migrate_points(content: &mut Value, scale: ParamRange) {
    let Some(points) = content.get_mut("points") else { return };
    let Ok(mut old) = Vec::<OldPoint>::deserialize(&*points) else { return };
    old.sort_by(|a, b| a.time_beat.total_cmp(&b.time_beat));
    let mut new = Vec::with_capacity(old.len());
    let mut before = None;
    for p in old {
        let mut last = if matches!(p.curve, OldCurve::Hold) { json!("Hold") } else { json!("Linear") };
        if let Some(from) = before.replace(p) {
            let mut pieces = pieces(from, p, scale);
            last = pieces.pop().map_or(last, |(_, curve)| curve);
            new.extend(pieces.into_iter().map(|(u, curve)| {
                let time = from.time_beat + (p.time_beat - from.time_beat) * u;
                let value = from.value + (p.value - from.value) * p.curve.progress(u);
                json!({ "time_beat": time, "value": value, "curve": curve })
            }));
        }
        new.push(json!({ "id": p.id, "time_beat": p.time_beat, "value": p.value, "curve": last }));
    }
    *points = Value::Array(new);
}

/// `from` から `to` への線を、目盛 `scale` の上の形に直したもの (それぞれの終わり 0..=1 と曲線)。直すまでもなければ空。
fn pieces(from: OldPoint, to: OldPoint, scale: ParamRange) -> Vec<(f64, Value)> {
    let moves = to.time_beat > from.time_beat && scale.progress(from.value, to.value, to.value).is_some();
    if !moves || matches!(to.curve, OldCurve::Hold) {
        return Vec::new();
    }
    let height = |u: f64| {
        let value = from.value + (to.value - from.value) * to.curve.progress(u);
        scale.progress(from.value, to.value, value).unwrap_or(u)
    };
    // 点を細かく打って録った線は、どの区間も目盛の上でほとんどまっすぐ。
    if (1..8).all(|i| (height(f64::from(i) / 8.0) - f64::from(i) / 8.0).abs() < STRAIGHT_ENOUGH) {
        return Vec::new();
    }
    let on_tempo = scale == tempo();
    if !on_tempo {
        let (bend, miss) = fit(height, s_curve);
        if miss <= TOLERANCE && miss < fit(height, arc).1 {
            return vec![(1.0, json!({ "SCurve": { "bend": bend } }))];
        }
    }
    let mut arcs = arcs(&height, if on_tempo { TEMPO_TOLERANCE } else { TOLERANCE });
    if on_tempo {
        keep_times(&mut arcs, &height, (from.value, to.value));
    }
    // 弧と直線の差は、高さの `|bend| / 8` まで。
    let is_straight = |bend: f32| f64::from(bend).abs() < 8.0 * STRAIGHT_ENOUGH && !on_tempo;
    let shape = |bend: f32| if is_straight(bend) { json!("Linear") } else { json!({ "Arc": { "bend": bend } }) };
    arcs.into_iter().map(|(end, bend)| (end, shape(bend))).collect()
}

/// テンポの線 (`a` → `b` BPM の中を `height` で進む) では、それぞれの弧を通り抜ける時間が元と同じになるように曲がりを
/// 決め直す。時間が違うと、そこから後ろの拍がぜんぶずれる。
fn keep_times(arcs: &mut [(f64, f32)], height: &impl Fn(f64) -> f64, (a, b): (f64, f64)) {
    const N: u32 = 128;
    let time = |h: &dyn Fn(f64) -> f64| -> f64 {
        let bpm = |i: u32| (a + (b - a) * h((f64::from(i) + 0.5) / f64::from(N))).clamp(1.0, 1000.0);
        (0..N).map(|i| 1.0 / bpm(i)).sum()
    };
    let mut from = 0.0;
    for (to, bend) in arcs {
        let (low, width) = (height(from), *to - from);
        let rise = height(*to) - low;
        let want = time(&|u| height(from + width * u));
        // 曲がりを増やすと動き出しが遅れるので、速くなっていく線では時間が延び、遅くなっていく線では縮む。
        let speeds_up = (b - a) * rise > 0.0;
        let (mut lo, mut hi) = (-MAX_BEND, MAX_BEND);
        for _ in 0..32 {
            let mid = f32::midpoint(lo, hi);
            if (time(&|u| low + rise * arc(u, mid)) < want) == speeds_up { lo = mid } else { hi = mid }
        }
        *bend = f32::midpoint(lo, hi);
        from = *to;
    }
}

fn migrate_mseg(points: &mut Value) {
    let Ok(old) = Vec::<OldMsegPoint>::deserialize(&*points) else { return };
    let mut new = Vec::with_capacity(old.len());
    for (i, p) in old.iter().enumerate() {
        let height = |u: f64| u.powf((-4.0 * p.curve).exp2());
        let pieces = match old.get(i + 1) {
            Some(next) if p.curve != 0.0 && next.value != p.value => arcs(&height, TOLERANCE),
            _ => vec![(1.0, 0.0)],
        };
        let next = old.get(i + 1).unwrap_or(p);
        let mut start = 0.0;
        for (end, bend) in pieces {
            let time = p.time + (next.time - p.time) * start;
            let value = p.value + (next.value - p.value) * height(start);
            new.push(json!({ "time": time, "value": value, "bend": bend }));
            start = end;
        }
    }
    *points = Value::Array(new);
}

/// 形 `g` (0 → 0、1 → 1) を `tolerance` までの離れでなぞる弧の、それぞれの終わり (0..=1) と曲がり。
fn arcs(g: &impl Fn(f64) -> f64, tolerance: f64) -> Vec<(f64, f32)> {
    let mut out = Vec::new();
    push_arcs(g, (0.0, 1.0), tolerance, MAX_SPLITS, &mut out);
    out
}

fn push_arcs(
    g: &impl Fn(f64) -> f64,
    (from, to): (f64, f64),
    tolerance: f64,
    splits: u32,
    out: &mut Vec<(f64, f32)>,
) {
    // `from..to` に当てた 1 本の弧の曲がりと、元の線からの離れ (`g` 全体の高さに対する比)。
    let piece = |from: f64, to: f64| {
        let (low, rise) = (g(from), g(to) - g(from));
        let (bend, miss) = if rise.abs() < 1e-9 { (0.0, 0.0) } else { fit(|u| (g(from + (to - from) * u) - low) / rise, arc) };
        (bend, miss * rise.abs())
    };
    let (bend, miss) = piece(from, to);
    if miss <= tolerance || splits == 0 {
        out.push((to, bend));
        return;
    }
    // 両側が同じだけ離れる所で割る。
    let (mut lo, mut hi) = (from, to);
    for _ in 0..12 {
        let cut = f64::midpoint(lo, hi);
        if piece(from, cut).1 < piece(cut, to).1 { lo = cut } else { hi = cut }
    }
    push_arcs(g, (from, hi), tolerance, splits - 1, out);
    push_arcs(g, (hi, to), tolerance, splits - 1, out);
}

/// 形 `g` (0 → 0、1 → 1) にいちばん近い `shape` ([`arc`] / [`s_curve`]) の曲がりと、そのときの高さの差の最大。
fn fit(g: impl Fn(f64) -> f64, shape: fn(f64, f32) -> f64) -> (f32, f64) {
    const N: usize = 48;
    let at = |i: usize| (i + 1) as f64 / (N + 1) as f64;
    let want: [f64; N] = std::array::from_fn(|i| g(at(i)));
    let miss = |bend: f32| want.iter().enumerate().map(|(i, w)| (shape(at(i), bend) - w).abs()).fold(0.0, f64::max);
    // 高さはどの `u` でも `bend` に対して単調なので、差の最大は谷が 1 つ。
    let (mut lo, mut hi) = (-MAX_BEND, MAX_BEND);
    for _ in 0..40 {
        let third = (hi - lo) / 3.0;
        if miss(lo + third) < miss(hi - third) { hi -= third } else { lo += third }
    }
    let bend = f32::midpoint(lo, hi);
    (bend, miss(bend))
}

fn items(list: Option<&mut Value>) -> impl Iterator<Item = &mut Value> {
    list.and_then(Value::as_array_mut).into_iter().flatten()
}

/// グループの X / Y は、目盛が 0..1 から -1..1 に広がった。変調の深さ (目盛の幅に対する割合) を半分にして、同じだけ
/// 動くようにする。その深さを動かす変調とレーンも同じ。
pub(super) fn halve_group_shift_depths(song: &mut Song) {
    use GroupTransformParam::{X, Y};
    let halved = |target: &AutomationTarget, ids: &BTreeSet<u32>| match target {
        AutomationTarget::GroupTransform(X | Y) => true,
        AutomationTarget::ModRoutingDepth { routing_id } => ids.contains(routing_id),
        _ => false,
    };
    let mut ids = BTreeSet::new();
    loop {
        let routings = song.tracks.iter().flat_map(|t| &t.mod_routings).chain(&song.song_mod_routings);
        let found: BTreeSet<u32> = routings.filter(|r| halved(&r.target, &ids)).map(|r| r.id).collect();
        if found == ids {
            break;
        }
        ids = found;
    }
    for r in song.tracks.iter_mut().flat_map(|t| &mut t.mod_routings).chain(&mut song.song_mod_routings) {
        if halved(&r.target, &ids) {
            r.depth /= 2.0;
        }
    }
    let halves = |lane: &AutomationLane| {
        matches!(lane.target, AutomationTarget::ModRoutingDepth { .. }) && halved(&lane.target, &ids)
    };
    let shown_by = |song: &Song, ours: bool| -> BTreeSet<ContentId> {
        let lanes = song.all_automation_lanes().filter(|lane| halves(lane) == ours);
        lanes.flat_map(AutomationLane::all_clips).map(|clip| clip.content_id).collect()
    };
    // v55 では、リンクのまま別の対象のレーンへも置けた。半分にしないレーンも見せている中身は、写しの方を半分にする。
    let others = shown_by(song, false);
    let mut own = BTreeMap::new();
    for id in shown_by(song, true) {
        if song.clip_contents.contains_key(&id) {
            own.insert(id, if others.contains(&id) { song.fork_content(id) } else { id });
        }
    }
    let lanes = song.tracks.iter_mut().flat_map(|t| &mut t.automation_lanes).chain(&mut song.song_lanes);
    for lane in lanes.filter(|lane| halves(lane)) {
        lane.default_value /= 2.0;
        for clip in lane.all_clips_mut() {
            clip.content_id = own.get(&clip.content_id).copied().unwrap_or(clip.content_id);
        }
    }
    for id in own.values() {
        if let Some(ClipContent::Automation(content)) = song.clip_contents.get_mut(id) {
            content.points.iter_mut().for_each(|p| p.value /= 2.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{apply_modulation, evaluate_clip};
    use crate::model::{
        AutomationClip, AutomationContent, AutomationCurve, AutomationPoint, ModRouting, ModSource, ModSourceKind,
        MsegConfig, MsegPoint, Polarity, ProjectFile, Track, TrackBuiltinParam,
    };

    const BEATS: f64 = 8.0;
    const PAN: AutomationTarget = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan);
    const VOLUME: AutomationTarget = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
    const SCALE: AutomationTarget = AutomationTarget::GroupTransform(GroupTransformParam::ScaleX);

    /// `song` を版 `version` のファイルに書き、`edit` で当時の JSON に直して開く。
    fn load_as(version: u32, song: &Song, edit: impl Fn(&mut Value)) -> Song {
        let mut file = serde_json::to_value(ProjectFile { version, song: song.clone(), view: None }).unwrap();
        edit(&mut file["song"]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.daw");
        std::fs::write(&path, file.to_string()).unwrap();
        super::super::load_project(&path).unwrap().song
    }

    /// 頭から `BEATS` 拍まで中身 `content_id` を置いたレーン。
    fn lane(target: &AutomationTarget, content_id: ContentId) -> AutomationLane {
        let clip = AutomationClip { id: 1, start_beat: 0.0, length_beats: BEATS, content_id, ..AutomationClip::default() };
        AutomationLane { id: 1, clips: vec![clip], ..AutomationLane::new(target.clone(), 0.5) }
    }

    /// 中身 `content_id` のレーンを持つトラックを足す。
    fn add_lane(song: &mut Song, target: &AutomationTarget, content_id: ContentId) {
        let id = u32::try_from(song.tracks.len()).unwrap() + 1;
        song.tracks.push(Track { id, automation_lanes: vec![lane(target, content_id)], ..Track::default() });
    }

    /// 0 拍の `from` から `BEATS` 拍の `to` までの 2 点を持つ中身。
    fn line(song: &mut Song, from: f64, to: f64, name: &str) -> ContentId {
        let points = vec![
            AutomationPoint { id: 1, value: from, ..AutomationPoint::default() },
            AutomationPoint { id: 2, time_beat: BEATS, value: to, ..AutomationPoint::default() },
        ];
        song.alloc_content(ClipContent::Automation(AutomationContent { points, next_point_id: 3 }), name.into())
    }

    fn source(kind: ModSourceKind) -> ModSource {
        ModSource { id: 1, owner_track_id: 1, color: [0.5; 3], kind, enabled: true }
    }

    fn content_of(song: &Song, track: usize) -> &AutomationContent {
        let id = song.tracks[track].automation_lanes[0].clips[0].content_id;
        let ClipContent::Automation(content) = &song.clip_contents[&id] else { panic!("オートメーション") };
        content
    }

    /// v55 までの評価 (実単位の上の進み)。
    fn old_progress(curve: &Value, u: f64) -> f64 {
        if let Some(bend) = curve.pointer("/Exponential/bend").and_then(Value::as_f64) {
            return u.powf(2f64.powf(bend));
        }
        if let Some(tension) = curve.pointer("/Bezier/tension").and_then(Value::as_f64) {
            let ends = if tension >= 0.0 { (0.0, 1.0) } else { (1.0, 0.0) };
            let c1 = 1.0 / 3.0 + (ends.0 - 1.0 / 3.0) * tension.abs();
            let c2 = 2.0 / 3.0 + (ends.1 - 2.0 / 3.0) * tension.abs();
            let v = 1.0 - u;
            return 3.0 * v * v * u * c1 + 3.0 * v * u * u * c2 + u.powi(3);
        }
        if curve == "Hold" && u < 1.0 { 0.0 } else { u }
    }

    fn old_curves() -> Vec<Value> {
        let bends = [-1.0, -0.673, -0.4, 0.5, 1.0].map(|b| json!({ "Exponential": { "bend": b } }));
        let tensions = [-1.0, -0.5, 0.5, 1.0].map(|t| json!({ "Bezier": { "tension": t } }));
        [json!("Hold"), json!("Linear")].into_iter().chain(bends).chain(tensions).collect()
    }

    /// どの目盛のどの曲線も、開くと元と同じに動く (版 54 / 55 のどちらも)。まっすぐな目盛の直線と階段は、点もそのまま。
    #[test]
    fn old_lines_move_the_same_after_loading() {
        let curves = old_curves();
        let ranges = [
            (PAN, -1.0, 1.0),
            (PAN, 0.5, -0.25),
            (VOLUME, 0.0, 1.0),
            (VOLUME, 1.0, 0.0),
            (VOLUME, 1.0, 0.5),
            (SCALE, 0.1, 10.0),
            (SCALE, 4.0, 0.5),
        ];
        let mut song = Song::default();
        song.tracks.clear();
        let mut cases = Vec::new();
        for (target, from, to) in &ranges {
            for curve in &curves {
                let content = line(&mut song, *from, *to, "");
                add_lane(&mut song, target, content);
                cases.push((target, *from, *to, curve, content.to_string()));
            }
        }
        for version in [54, 55] {
            let loaded = load_as(version, &song, |song| {
                for (_, _, _, curve, content) in &cases {
                    song["clip_contents"][content]["points"][1]["curve"] = (*curve).clone();
                }
            });
            let mut most = 0;
            for (i, (target, from, to, curve, _)) in cases.iter().enumerate() {
                let range = target_range(target, None);
                let content = content_of(&loaded, i);
                most = most.max(content.points.len());
                let height = |v: f64| range.progress(*from, *to, v).unwrap();
                for step in 0..=400 {
                    let u = f64::from(step) / 400.0;
                    let was = height(from + (to - from) * old_progress(curve, u));
                    let now = height(evaluate_clip(content, range, BEATS * u));
                    assert!((now - was).abs() < TOLERANCE + 0.01, "{target:?} {from}→{to} {curve} u {u}: {was} → {now}");
                }
                let (first, last) = (&content.points[0], &content.points[content.points.len() - 1]);
                assert_eq!((first.id, first.value, last.id, last.value), (1, *from, 2, *to), "元の点は動かない");
                if *curve == "Hold" || (*curve == "Linear" && **target == PAN) {
                    assert_eq!(content.points.len(), 2);
                    assert_eq!(last.curve, if *curve == "Hold" { AutomationCurve::Hold } else { AutomationCurve::Linear });
                }
            }
            assert!(most <= 7, "1 区間に足す点は 5 つまで: {most}");
        }
    }

    /// v55 の build (e4248ffb) が保存した曲を開くと、その build が鳴らしていた値と同じに動く。`v55_curves.json` は、同じ
    /// build が 1/8 拍 (MSEG は 1/128 周) ごとに出した値。
    #[test]
    fn a_song_saved_by_v55_plays_the_same() {
        #[derive(Deserialize)]
        struct Lane {
            target: AutomationTarget,
            values: Vec<f64>,
        }
        #[derive(Deserialize)]
        struct Swing {
            id: u32,
            ends: (f64, f64),
        }
        #[derive(Deserialize)]
        struct Heard {
            lanes: Vec<Lane>,
            mseg: Vec<f32>,
            seconds: Vec<f64>,
            swings: Vec<Swing>,
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let song = super::super::load_project(dir.join("v55_curves.daw")).unwrap().song;
        let was: Heard = serde_json::from_str(&std::fs::read_to_string(dir.join("v55_curves.json")).unwrap()).unwrap();
        let (lanes, routings) = song.param_stores(1).unwrap();
        let beats = |i: usize| i as f64 / 8.0;
        for Lane { target, values } in &was.lanes {
            let lane = lanes.iter().find(|l| l.target == *target).unwrap();
            let range = target_range(target, None);
            // Group の Y の範囲が 2 倍になったぶん、それを揺らす深さは半分になる。
            let by = if matches!(target, AutomationTarget::ModRoutingDepth { .. }) { 0.5 } else { 1.0 };
            for (i, was) in values.iter().enumerate().take(values.len() - 1) {
                let now = crate::automation::lane_value_at(lane, &song.clip_contents, beats(i));
                let (now, was) = (range.to_norm(now), range.to_norm(was * by));
                assert!((now - was).abs() < TOLERANCE, "{target:?} {} 拍: {was} → {now}", beats(i));
            }
        }
        let ModSourceKind::Mseg(mseg) = &song.mod_sources[0].kind else { panic!("MSEG") };
        for (i, was) in was.mseg.iter().enumerate() {
            let now = crate::modulators::mseg_sample(&mseg.points, i as f32 / 128.0);
            assert!((now - was).abs() < 0.06, "MSEG {i}/128: {was} → {now}");
        }
        let time = crate::tempo_map::TempoMap::from_song(&song);
        for (i, was) in was.seconds.iter().enumerate() {
            let now = time.beat_to_seconds(beats(i));
            assert!((now - was).abs() < 0.005, "{} 拍: {was} 秒 → {now} 秒", beats(i));
        }
        for Swing { id, ends } in &was.swings {
            let r = routings.iter().find(|r| r.id == *id).unwrap();
            let at = |s: f32| apply_modulation(&r.target, 0.5, std::slice::from_ref(r), |_| Some(s));
            assert!((at(0.0) - ends.0).abs() < 1e-6 && (at(1.0) - ends.1).abs() < 1e-6, "{:?}: {} {}", r.target, at(0.0), at(1.0));
        }
    }

    /// テンポの線は、曲がっていても、開いた後の曲の時刻が元と変わらない (線の途中は 5 ms まで、線の後ろは同じ)。
    #[test]
    fn a_bent_tempo_line_keeps_the_time() {
        const STEPS: u32 = 256;
        for (from, to) in [(60.0, 180.0), (150.0, 70.0), (120.0, 140.0)] {
            for curve in old_curves() {
                let mut song = Song::default();
                let content = line(&mut song, from, to, "");
                song.song_lanes.push(lane(&AutomationTarget::SongTempo, content));
                let loaded = load_as(55, &song, |song| {
                    song["clip_contents"][&content.to_string()]["points"][1]["curve"] = curve.clone();
                });
                let now = crate::tempo_map::TempoMap::from_song(&loaded);
                let mut was = 0.0;
                for i in 0..STEPS {
                    let u = (f64::from(i) + 0.5) / f64::from(STEPS);
                    was += BEATS / f64::from(STEPS) * 60.0 / (from + (to - from) * old_progress(&curve, u));
                    let end = f64::from(i + 1) / f64::from(STEPS);
                    let late = now.beat_to_seconds(BEATS * end) - was;
                    let allowed = if end == 1.0 { 0.0005 } else { 0.005 };
                    assert!(late.abs() < allowed, "{from}→{to} {curve} {end}: {late} 秒");
                }
            }
        }
    }

    /// 目盛の違うレーンが同じ中身を使っていれば、レーンごとの中身に分ける (名前も写す)。どちらも元と同じに動く。
    #[test]
    fn a_content_shared_across_scales_is_split() {
        let mut song = Song::default();
        song.tracks.clear();
        let shared = line(&mut song, 0.0, 1.0, "フェード");
        for target in [PAN, VOLUME, PAN, VOLUME] {
            add_lane(&mut song, &target, shared);
        }
        let loaded = load_as(55, &song, |_| {});
        let ids: Vec<ContentId> = loaded.tracks.iter().map(|t| t.automation_lanes[0].clips[0].content_id).collect();
        assert_eq!((ids[0], ids[2]), (shared, shared));
        assert!(ids[1] == ids[3] && ids[1] != shared, "同じ目盛のレーンは共有したまま: {ids:?}");
        assert!(ids.iter().all(|id| loaded.clip_contents[id].automation_points().is_some()));
        assert_eq!(loaded.clip_content_names[&ids[1]], "フェード");
        assert_eq!(content_of(&loaded, 0).points.len(), 2, "まっすぐな目盛では直線のまま");
        for (track, target) in [(0, PAN), (1, VOLUME)] {
            let range = target_range(&target, None);
            let now = evaluate_clip(content_of(&loaded, track), range, BEATS / 2.0);
            assert!((range.to_norm(now) - range.to_norm(0.5)).abs() < TOLERANCE, "{target:?}: {now}");
        }
    }

    #[test]
    fn old_mseg_segments_keep_their_shape() {
        for curve in [-0.5, -0.1, 0.0, 0.1, 0.4] {
            let point = |time: f32, value: f32| MsegPoint { time, value, bend: 0.0 };
            let config = MsegConfig { points: vec![point(0.0, 0.2), point(0.5, 1.0), point(1.0, 0.0)], ..MsegConfig::default() };
            let mut song = Song { tracks: vec![Track { id: 1, ..Track::default() }], ..Song::default() };
            song.mod_sources.push(source(ModSourceKind::Mseg(config)));
            let loaded = load_as(54, &song, |song| {
                for p in song["mod_sources"][0]["kind"]["Mseg"]["points"].as_array_mut().unwrap() {
                    let p = p.as_object_mut().unwrap();
                    p.remove("bend");
                    p.insert("curve".into(), json!(curve));
                }
            });
            let ModSourceKind::Mseg(now) = &loaded.mod_sources[0].kind else { panic!("MSEG") };
            for step in 0..=200 {
                let q = step as f32 / 200.0;
                let (t, from, to) = if q < 0.5 { (q * 2.0, 0.2, 1.0) } else { (q * 2.0 - 1.0, 1.0, 0.0) };
                let was = from + (to - from) * t.powf(2f32.powf(-4.0 * curve));
                let now = crate::modulators::mseg_sample(&now.points, q);
                assert!((now - was).abs() < 0.06, "curve {curve} q {q}: {was} → {now}");
            }
        }
    }

    /// 変調の振れる端は、開いても変わらない。音量の深さは振幅に対する割合のままで、グループの X / Y は目盛が広がったぶん
    /// 半分になる (その深さを動かす変調とレーンも)。
    #[test]
    fn modulation_swings_to_the_same_ends() {
        use Polarity::{Bipolar, Unipolar};
        let y = AutomationTarget::GroupTransform(GroupTransformParam::Y);
        let depth_of = |routing_id| AutomationTarget::ModRoutingDepth { routing_id };
        // (対象, 極性, 変調前の値, 振れる端)。
        let cases = [
            (y.clone(), Unipolar, 0.3, (0.3, 0.5)),
            (y, Bipolar, 0.3, (0.1, 0.5)),
            (VOLUME, Unipolar, 0.8, (0.8, 1.2)),
            (VOLUME, Bipolar, 0.8, (0.4, 1.2)),
            (PAN, Bipolar, 0.0, (-0.4, 0.4)),
        ];
        let mut song = Song::default();
        song.mod_sources.push(source(ModSourceKind::default()));
        let content = line(&mut song, 0.1, 0.4, "");
        let targets = cases.iter().map(|(t, p, ..)| (t.clone(), *p)).chain([(depth_of(1), Unipolar), (depth_of(5), Unipolar)]);
        let routing = |(id, (target, polarity))| ModRouting { id, target, source_id: 1, depth: 0.2, polarity, enabled: true };
        song.tracks = vec![Track {
            id: 1,
            automation_lanes: vec![lane(&depth_of(1), content)],
            mod_routings: (1..).zip(targets).map(routing).collect(),
            ..Track::default()
        }];
        for (version, moved) in [(55, 0.1), (56, 0.2)] {
            let loaded = load_as(version, &song, |_| {});
            let track = &loaded.tracks[0];
            let depths: Vec<f32> = track.mod_routings.iter().map(|r| r.depth).collect();
            assert_eq!(depths, [moved, moved, 0.2, 0.2, 0.2, moved, 0.2], "版 {version}");
            let values: Vec<f64> = content_of(&loaded, 0).points.iter().map(|p| p.value).collect();
            let by = f64::from(moved) / f64::from(0.2_f32);
            assert_eq!((track.automation_lanes[0].default_value, values), (0.5 * by, vec![0.1 * by, 0.4 * by]));
            for (r, (_, _, base, (low, high))) in track.mod_routings.iter().zip(&cases).filter(|_| version == 55) {
                let at = |s: f32| apply_modulation(&r.target, *base, std::slice::from_ref(r), |_| Some(s));
                assert!((at(0.0) - low).abs() < 1e-6 && (at(1.0) - high).abs() < 1e-6, "{:?}: {} {}", r.target, at(0.0), at(1.0));
            }
        }
    }

    /// 半分にする深さのレーンと同じ中身を、別の対象のレーンも見せていれば、別のレーンの線は元のまま。
    #[test]
    fn a_content_shared_with_a_halved_depth_is_split() {
        let mut song = Song::default();
        song.mod_sources.push(source(ModSourceKind::default()));
        let shared = line(&mut song, 0.2, 0.8, "揺れ");
        let bent = line(&mut song, 0.0, 1.0, "");
        song.ids.next_content_id = 1; // 番号の控えが遅れているファイル。
        let target = AutomationTarget::GroupTransform(GroupTransformParam::X);
        let routing = ModRouting { id: 1, target, source_id: 1, depth: 0.2, polarity: Polarity::Unipolar, enabled: true };
        // 音量とパンが分け合う中身もあると、目盛ごとに分けた写しも増える。
        let lanes = [(AutomationTarget::ModRoutingDepth { routing_id: 1 }, shared), (PAN, shared), (VOLUME, bent), (SCALE, bent)];
        let lanes = (1..).zip(lanes).map(|(id, (target, content))| AutomationLane { id, ..lane(&target, content) }).collect();
        song.tracks = vec![Track { id: 1, automation_lanes: lanes, mod_routings: vec![routing], ..Track::default() }];

        let loaded = load_as(55, &song, |_| {});
        let ids: Vec<ContentId> = loaded.tracks[0].automation_lanes.iter().map(|l| l.clips[0].content_id).collect();
        let values = |id: ContentId| -> Vec<f64> {
            loaded.clip_contents[&id].automation_points().expect("点").iter().map(|p| p.value).collect()
        };
        assert_eq!((values(ids[0]), values(ids[1])), (vec![0.1, 0.4], vec![0.2, 0.8]));
        assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 4, "{ids:?}");
        assert_eq!(loaded.clip_content_names[&ids[0]], "揺れ");
    }
}
