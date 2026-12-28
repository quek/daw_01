//! handler::automation_points_clipboard — オートメーションの点の copy / paste。貼り先はレーン + 拍 (アレンジ) か、
//! クリップの key (Automation Editor)。
//!
//! 高さは目盛の上の 0..=1 で運ぶので、別の対象のレーンへ貼っても形が変わらない。2 点以上を貼ると、最初の点から最後の
//! 点までの間だけが貼った形になり、外側の線は動かない。

use common::automation::add_point_on_line;
use common::model::{
    AutomationClipKey, AutomationContent, AutomationLaneKey, AutomationPoint, AutomationPointKey, BEAT_EPS, ContentId,
    ParamRange,
};

use crate::clipboard::{ClipboardEnvelope, ClipboardPayload, CopiedPoint};
use crate::state::AppData;

impl AppData {
    /// 選択中の点を OS clipboard に載せる形にする。拍は最初の点から数える (クリップをまたいでも曲の上の間隔のまま)。
    /// 戻り値は `(json, 点数)`。
    pub fn copy_points_clip(&self) -> Option<(String, usize)> {
        let song = self.cur.song_doc.song();
        let picked = |k: &AutomationPointKey| {
            let (clip, content) = song.automation_clip(k.clip)?;
            let index = content.index_of(k.point)?;
            let p = &content.points[index];
            let height = self.lane_scale(k.clip.lane_key())?.height(p.value);
            let copied = CopiedPoint { time_beat: clip.content_to_song_beat(p.time_beat), height, curve: p.curve };
            Some((copied, (clip.start_beat, index), (clip.content_id, p.id)))
        };
        let mut picked: Vec<_> = self.live_automation_points().iter().filter_map(picked).collect();
        // 曲の順。同じ拍の点どうしは、選んだ順ではなく線の上の順。
        picked.sort_by(|(p, (start, i), _), (q, (other, j), _)| {
            p.time_beat.total_cmp(&q.time_beat).then(start.total_cmp(other)).then(i.cmp(j))
        });
        let (mut points, mut ids): (Vec<CopiedPoint>, Vec<(ContentId, u32)>) = (Vec::new(), Vec::new());
        for (p, _, id) in picked {
            // 分けたクリップの境目の点は両方のクリップに見えていて、鍵が 2 つある。
            let mut here = points.iter().zip(&ids).rev().take_while(|(k, _)| p.time_beat - k.time_beat <= BEAT_EPS);
            if here.all(|(_, k)| *k != id) {
                points.push(p);
                ids.push(id);
            }
        }
        let first = points.first()?.time_beat;
        for p in &mut points {
            p.time_beat -= first;
        }
        let count = points.len();
        let json = ClipboardEnvelope::new(self.clipboard_source(), ClipboardPayload::AutomationPoints(points)).to_json()?;
        Some((json, count))
    }

    /// 点を、レーンの `song_beat` (曲の拍) にあるクリップへ貼る。クリップが無ければ貼らない。戻り値は貼った数。
    pub fn paste_points_at(&mut self, points: Vec<CopiedPoint>, lane_key: AutomationLaneKey, song_beat: f64) -> usize {
        let Some(lane) = self.cur.song_doc.song().automation_lane_by_key(lane_key.track, lane_key.lane) else {
            return 0;
        };
        let Some(clip) = lane.clip_at(song_beat) else {
            if !points.is_empty() {
                self.ui_ephemeral.status_message =
                    "貼り付け先の automation clip がありません (レーンの空き)".to_string();
            }
            return 0;
        };
        let dest = AutomationClipKey { track: lane_key.track, lane: lane_key.lane, clip: clip.id };
        let window_beat = song_beat - clip.start_beat;
        self.paste_points_into_clip(points, dest, window_beat)
    }

    /// 点を、クリップの `window_beat` (窓の左端からの拍) に貼り、見えている分を選ぶ。戻り値は貼った数。
    pub fn paste_points_into_clip(
        &mut self,
        points: Vec<CopiedPoint>,
        dest: AutomationClipKey,
        window_beat: f64,
    ) -> usize {
        let Some(scale) = self.lane_scale_or_say(dest.lane_key()) else {
            return 0;
        };
        let mut ids = Vec::new();
        self.edit_song_checked(|song| {
            let Some(offset) = song.automation_clip(dest).map(|(clip, _)| clip.content_offset_beats) else {
                return false;
            };
            let Some(content) = song.automation_content_mut(dest) else { return false };
            ids = put_on_line(content, scale, &points, window_beat + offset);
            !ids.is_empty()
        });
        let pasted = ids.len();
        if pasted > 0 {
            self.select_automation_points(ids.into_iter().map(|point| AutomationPointKey { clip: dest, point }).collect());
            self.drop_undisplayed_automation_points();
        }
        pasted
    }
}

/// 点 (時間順、最初が 0 拍) を、中身の `at` 拍から線に入れる。戻り値は入れた点の id。
///
/// 幅があれば、その間にあった点は消し、両端には元の線の値の点を残す (外側の線が動かないように)。1 点だけなら線の途中に
/// 点を足すのと同じで、前後の点とつながる。
fn put_on_line(content: &mut AutomationContent, scale: ParamRange, points: &[CopiedPoint], at: f64) -> Vec<u32> {
    let mut new: Vec<AutomationPoint> = Vec::with_capacity(points.len());
    for p in points {
        let value = scale.value_at_height(p.height);
        new.push(AutomationPoint { id: content.alloc_point_id(), time_beat: at + p.time_beat, value, curve: p.curve });
    }
    let (Some(first), Some(last)) = (new.first(), new.last()) else {
        return Vec::new();
    };
    let (from, to) = (first.time_beat, last.time_beat);
    let ids = new.iter().map(|p| p.id).collect();
    if !content.points.is_empty() {
        for edge in [from, to] {
            if !content.points.iter().any(|p| p.time_beat == edge) {
                add_point_on_line(content, scale, edge);
            }
        }
    }
    // 高さから値へ戻すときの丸めで、同じ点どうしでも最後の桁は揃わない。
    let same_height = |a: &AutomationPoint, b: &AutomationPoint| (scale.height(a.value) - scale.height(b.value)).abs() < 1e-6;
    let mut left = content.points.partition_point(|p| p.time_beat < from);
    let mut right = content.points.partition_point(|p| p.time_beat <= to);
    if to > from && left < right {
        // 端の値が貼る点と同じなら、点は 1 つで足りる (手前の線の形は、貼る点が引き継ぐ)。
        if same_height(&content.points[left], &new[0]) {
            new[0].curve = content.points[left].curve;
        } else {
            left += 1;
        }
        if !same_height(&content.points[right - 1], &new[new.len() - 1]) {
            right -= 1;
        }
    }
    content.points.splice(left..right.max(left), new);
    ids
}

#[cfg(test)]
mod tests {
    use common::automation::evaluate_clip;
    use common::model::{AutomationClip, AutomationCurve, AutomationLane, AutomationTarget, ClipContent, TrackBuiltinParam};

    use super::*;

    const UNIT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 1.0 };

    fn line(points: &[(f64, f64, AutomationCurve)]) -> AutomationContent {
        AutomationContent::from_points(points.iter().copied())
    }

    fn copied(points: &[(f64, f64, AutomationCurve)]) -> Vec<CopiedPoint> {
        points.iter().map(|&(time_beat, height, curve)| CopiedPoint { time_beat, height, curve }).collect()
    }

    /// 貼った範囲はコピーした形になり、外側の線は 1 か所も動かない。
    #[test]
    fn pasting_replaces_the_line_between_the_first_and_last_point() {
        let arc = AutomationCurve::Arc { bend: 2.0 };
        let zigzag = [
            (0.0, 0.2, AutomationCurve::Linear),
            (2.0, 0.8, arc),
            (4.0, 0.2, AutomationCurve::SCurve { bend: 3.0 }),
            (6.0, 0.8, AutomationCurve::Linear),
            (8.0, 0.2, arc),
        ];
        let shape = [(0.0, 0.5, AutomationCurve::Linear), (3.0, 0.9, arc)];
        let (before, source) = (line(&zigzag), line(&shape));
        for at in [1.3, 2.0, 5.0, 7.5] {
            let mut after = before.clone();
            let ids = put_on_line(&mut after, UNIT, &copied(&shape), at);
            assert_eq!(ids.len(), 2);
            for i in 0..1200 {
                let t = f64::from(i) * 0.01 + 0.0005;
                let inside = (at..at + 3.0).contains(&t);
                let want = if inside { evaluate_clip(&source, UNIT, t - at) } else { evaluate_clip(&before, UNIT, t) };
                let got = evaluate_clip(&after, UNIT, t);
                assert!((got - want).abs() < 1e-6, "拍 {at} に貼った後の拍 {t}: {got} (期待 {want})");
            }
        }
    }

    /// 1 点だけなら、線の途中に点を足すのと同じで前後とつながる。同じ拍の点は置き換わる。
    #[test]
    fn a_single_pasted_point_joins_its_neighbours() {
        let flat = [(0.0, 0.2, AutomationCurve::Linear), (4.0, 0.2, AutomationCurve::Linear)];
        let one = copied(&[(0.0, 0.8, AutomationCurve::Linear)]);
        let mut content = line(&flat);
        put_on_line(&mut content, UNIT, &one, 2.0);
        assert!((evaluate_clip(&content, UNIT, 1.0) - 0.5).abs() < 1e-6);
        assert!((evaluate_clip(&content, UNIT, 3.0) - 0.5).abs() < 1e-6);
        put_on_line(&mut content, UNIT, &one, 4.0);
        assert_eq!(content.points.len(), 3);
        assert!((evaluate_clip(&content, UNIT, 4.0) - 0.8).abs() < 1e-6);
    }

    /// 2 枚のクリップの点は、曲の上の間隔のまま運ぶ。左へ伸ばしたクリップの、中身の拍 0 より手前にも貼れる。
    #[test]
    fn points_keep_their_distance_in_the_song() {
        let mut app = crate::test_support::headless_app();
        let track = app.cur.song_doc.song().tracks[0].id;
        app.edit_song(|song| {
            let shape = line(&[(1.0, 0.5, AutomationCurve::Linear), (5.0, 1.5, AutomationCurve::Linear)]);
            let mut lane = AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0) };
            for start_beat in [0.0, 8.0] {
                let content_id = song.alloc_content(ClipContent::Automation(shape.clone()), String::new());
                lane.place_clip(AutomationClip { start_beat, length_beats: 8.0, content_id, ..AutomationClip::default() });
            }
            let content_id = song.alloc_content(ClipContent::Automation(AutomationContent::default()), String::new());
            let extended = AutomationClip { start_beat: 20.0, length_beats: 16.0, content_id, content_offset_beats: -4.0, ..AutomationClip::default() };
            lane.place_clip(extended);
            song.track_by_id_mut(track).expect("トラック").automation_lanes = vec![lane];
        });
        app.cur.view.look.expanded_automation_tracks.insert(track);
        let lane = AutomationLaneKey { track, lane: 1 };
        app.cur.selection.selected_automation_points = app.all_automation_points_in_lane(lane);
        let (json, count) = app.copy_points_clip().expect("コピーできる");
        let ClipboardPayload::AutomationPoints(points) = ClipboardEnvelope::from_json(&json).expect("json").payload else {
            panic!("点の payload");
        };
        assert_eq!(count, 4);
        assert_eq!(points.iter().map(|p| p.time_beat).collect::<Vec<_>>(), [0.0, 4.0, 8.0, 12.0]);

        assert_eq!(app.paste_points_at(points, lane, 21.0), 4);
        let selected = app.cur.selection.selected_automation_points.clone();
        let (_, pasted) = app.cur.song_doc.song().automation_clip(selected[0].clip).expect("貼った先のクリップ");
        assert_eq!(pasted.points.iter().map(|p| p.time_beat).collect::<Vec<_>>(), [-3.0, 1.0, 5.0, 9.0]);
        assert_eq!(selected.len(), 4);
    }

    /// 分けたクリップの境目に見える点は 1 つだけ写す。同じ拍に並ぶ段の点は、選んだ順によらず線の上の順で写す。
    #[test]
    fn each_point_of_the_line_is_copied_once_and_in_order() {
        let step = [(0.0, 0.2), (3.0, 0.4), (3.0, 0.9), (4.0, 0.8), (8.0, 0.2)].map(|(t, v)| (t, v, AutomationCurve::Linear));
        let mut app = crate::test_support::headless_app();
        let track = app.cur.song_doc.song().tracks[0].id;
        app.edit_song(|song| {
            let content_id = song.alloc_content(ClipContent::Automation(line(&step)), String::new());
            let mut lane = AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0) };
            lane.place_clip(AutomationClip { length_beats: 8.0, content_id, ..AutomationClip::default() });
            lane.split_at(4.0);
            song.track_by_id_mut(track).expect("トラック").automation_lanes = vec![lane];
        });
        app.cur.view.look.expanded_automation_tracks.insert(track);
        let mut keys = app.all_automation_points_in_lane(AutomationLaneKey { track, lane: 1 });
        assert_eq!(keys.len(), step.len() + 1, "境目の点は両方のクリップから選べる");
        keys.reverse();
        app.cur.selection.selected_automation_points = keys;
        let (json, _) = app.copy_points_clip().expect("コピーできる");
        let ClipboardPayload::AutomationPoints(points) = ClipboardEnvelope::from_json(&json).expect("json").payload else {
            panic!("点の payload");
        };
        let volume = common::automation::target_range(&AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), None);
        let copied: Vec<(f64, f64)> = points.iter().map(|p| (p.time_beat, (volume.value_at_height(p.height) * 1e6).round() / 1e6)).collect();
        assert_eq!(copied, step.map(|(t, v, _)| (t, v)));
    }
}
