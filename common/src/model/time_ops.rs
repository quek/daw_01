//! 時間範囲操作 — Live §6.11 の "…Time" コマンド群 (Cut / Paste / Duplicate / Delete Time /
//! Insert Silence) の Song 側プリミティブ。**全トラック縦断**で時間そのものを削除 / 挿入 /
//! 複製し、以降を詰める / 押し出す (`docs/plan_time_ops.md`)。動かすのは [`Song::ripple`] 1 本。

use super::camera_ops::PastedClips;
use super::content_split::note_cuts;
use super::{MediaManifest, MediaRemap};
use super::*;
use crate::timing::MAX_SONG_BEATS;

/// `[a, b)` が、時間として使える区間か。
fn is_time_range(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && !at_or_after(a, b)
}

/// 時間範囲 `[a, b)` の中身の写し。clipboard で運ぶ単位で、
/// Duplicate Time はプロセス内でそのまま貼る。位置はすべて **範囲の先頭 `a` からの相対**。
///
/// 貼り先は同じプロジェクトを前提にトラック id / レーン id で宛先を引く (無いものは
/// 落とす)。content は `contents` に写しを持ち、貼り先に同じ content が現存すれば
/// 共有 (linked)、無ければ写しから作る (`Song::alloc_content`)。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TimeRangeCopy {
    /// 範囲の長さ (拍)。貼るときに差し込む時間の長さ。
    pub span_beats: f64,
    /// 写した範囲の先頭 (元の曲の拍)。ショットが指すものが範囲の中か外かを決める。
    #[serde(default)]
    pub from_beat: f64,
    /// `(track id, 範囲に詰めた窓)`。
    pub clips: Vec<(u32, Clip)>,
    /// `(track id — `MASTER_TRACK_ID` は `song_lanes`, lane id, 範囲に詰めた窓)`。
    pub automation: Vec<(u32, u32, AutomationClip)>,
    /// 参照している content の写し (`content_id` → (content, 共有名))。
    pub contents: HashMap<ContentId, (ClipContent, String)>,
    /// content が参照する媒体 (音源 / 映像 / 画像) の写し。別プロジェクトへ貼るとき
    /// `Song::import_media` で取り込む (無いと `source_id` が宙に浮いて殻だけ貼られる)。
    #[serde(default, skip_serializing_if = "MediaManifest::is_empty")]
    pub media: MediaManifest,
    pub scale_changes: Vec<ScaleChange>,
    /// 範囲に完全に入っていたセクション帯 (`id` は貼り先で採番し直す)。
    pub sections: Vec<Section>,
    /// 範囲に詰めたコードトラックの箱 (`id` は貼り先で採番し直す)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chords: Vec<ChordEvent>,
    /// 範囲で効いていたカメラのショット。範囲の頭で割って作った写しは `id = 0`。同じプロジェクトへ貼るときだけ使う。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shots: Vec<Shot>,
}

impl TimeRangeCopy {
    /// OS clipboard から来た写し (= 外部入力) の値域を検証する。 非有限 / 負 / 長さ 0 の
    /// 位置を持つ要素は落とし、 `span_beats` が非有限か 0 以下なら `None`。
    /// 同じプロセス内 (Duplicate Time) の写しは通す必要が無い — clipboard 経由だけ。
    #[must_use]
    pub fn sanitized(mut self) -> Option<Self> {
        let span = self.span_beats;
        if !(span > 0.0 && span <= MAX_SONG_BEATS && (0.0..=MAX_SONG_BEATS).contains(&self.from_beat)) {
            return None;
        }
        // 写しは差し込んだ時間の中に収まる (はみ出すと、貼り先の後ろの中身を削る)。
        let ok = |start: f64, len: f64, off: f64| {
            start >= 0.0 && len > 0.0 && at_or_after(span, start + len) && off.is_finite()
        };
        self.clips
            .retain_mut(|(_, c)| ok(c.start_beat, c.length_beats, c.content_offset_beats) && c.sanitize());
        for (content, _) in self.contents.values_mut() {
            match content {
                ClipContent::Text(text) => text.sanitize(),
                ClipContent::Automation(a) => sort_automation_points(&mut a.points),
                _ => {}
            }
        }
        self.automation
            .retain(|(_, _, c)| ok(c.start_beat, c.length_beats, c.content_offset_beats));
        self.scale_changes.retain(|sc| beat_in_span(sc.beat, 0.0, span));
        sort_scale_changes(&mut self.scale_changes);
        self.sections.retain(|s| ok(s.start_beat, s.len_beats, 0.0));
        self.chords.retain(|c| ok(c.start_beat, c.len_beats, 0.0));
        let mut camera = CameraTrack { shots: self.shots };
        camera.sanitize();
        camera.shots.retain(|s| s.start_beat < span);
        self.shots = camera.shots;
        for c in &mut self.chords {
            c.chord = c.chord.sanitized();
        }
        Some(self)
    }
}

/// カットで範囲 `[a, b)` に頭を取られるクリップを、続きの片にする。読み上げは写した頭の片が持っていくので、貼り戻しても同じ文を
/// 2 回読まない (削除では、残った片が新しい頭から読む)。
pub fn mark_cut_tails(clips: &mut [Clip], a: f64, b: f64) {
    for clip in clips {
        let (start, end) = clip.song_window();
        if at_or_after(start, a) && cuts_span(b, start, end) {
            clip.continuation = true;
        }
    }
}

impl Song {
    /// `[a, b)` の中身を写す (Song は変えない)。範囲からはみ出すクリップは窓を範囲に
    /// 詰める (content は触らない)。`b <= a` なら `None`。
    #[must_use]
    pub fn copy_time_range(&self, a: f64, b: f64) -> Option<TimeRangeCopy> {
        if !is_time_range(a, b) {
            return None;
        }
        let mut out = TimeRangeCopy { span_beats: b - a, from_beat: a, ..Default::default() };
        let mut need: Vec<ContentId> = Vec::new();
        for t in &self.tracks {
            for mut cropped in t.clips.iter().filter_map(|c| c.piece(a, b)) {
                cropped.start_beat = (cropped.start_beat - a).max(0.0);
                // 写しは隣のクリップと組んでいないので、クロスフェードの張り出しは無い。
                cropped.xfade_lead_beats = 0.0;
                cropped.xfade_tail_beats = 0.0;
                need.push(cropped.content_id);
                out.clips.push((t.id, cropped));
            }
            for lane in &t.automation_lanes {
                crop_automation_lane(lane, t.id, a, b, &mut out, &mut need);
            }
        }
        for lane in &self.song_lanes {
            crop_automation_lane(lane, MASTER_TRACK_ID, a, b, &mut out, &mut need);
        }
        for cid in need {
            if out.contents.contains_key(&cid) {
                continue;
            }
            if let Some(content) = self.clip_contents.get(&cid) {
                let name = self.clip_content_names.get(&cid).cloned().unwrap_or_default();
                // 写しから content を作る貼り付け (別のプロジェクト / 元が消えた後) は、audio の take を元の編集から
                // 始める (`AudioEvent::take_origins`)。 現物を共有する貼り付けは写しを使わない。
                out.contents.insert(cid, (content.copied_from(self.project_id, cid), name));
            }
        }
        out.media = self.media_manifest_for(out.contents.values().map(|(c, _)| c));
        // 調は次の変化点まで続くので、範囲の頭で効いていた調も運ぶ。
        let head = self.scale_at(a).map(|sc| ScaleChange { beat: 0.0, ..*sc });
        let inside = self.scale_changes.iter().filter(|sc| cuts_span(sc.beat, a, b));
        out.scale_changes = head.into_iter().chain(inside.map(|sc| ScaleChange { beat: sc.beat - a, ..*sc })).collect();
        out.sections = self
            .sections
            .iter()
            .filter(|s| at_or_after(s.start_beat, a) && at_or_after(b, s.end_beat()))
            .map(|s| Section { start_beat: (s.start_beat - a).max(0.0), ..s.clone() })
            .collect();
        out.chords = self.chords_cropped(a, b);
        let mut camera = self.camera.clone();
        camera.split_at(self, a);
        camera.split_at(self, b);
        out.shots = camera
            .shots
            .into_iter()
            .filter(|s| beat_in_span(s.start_beat, a, b))
            .map(|s| Shot { start_beat: (s.start_beat - a).max(0.0), ..s })
            .collect();
        Some(out)
    }

    /// `[a, b)` の時間を全トラックから取り除いて詰める (Live の Delete Time / Cut Time)。
    /// 何もしなかったら `None`。
    pub fn delete_time_range(&mut self, a: f64, b: f64) -> Option<Ripple> {
        is_time_range(a, b).then(|| self.ripple(Ripple::Delete { a, b }, |_| ()))
    }

    /// `[a, b)` の写しを取って、時間ごと取り除く (Live の Cut Time)。写しは中身を範囲の両端で切った後に取るので、端を
    /// またいで鳴っていたノートも、貼り戻せば切れ目なく鳴る。後ろに残る片は写しの続きになる ([`mark_cut_tails`])。
    pub fn cut_time_range(&mut self, a: f64, b: f64) -> Option<(TimeRangeCopy, Ripple)> {
        if !is_time_range(a, b) {
            return None;
        }
        self.cut_contents_at(&[a, b]);
        self.tracks.iter_mut().for_each(|t| mark_cut_tails(&mut t.clips, a, b));
        Some((self.copy_time_range(a, b)?, self.delete_time_range(a, b)?))
    }

    /// `at` に `len` 拍の空き時間を差し込む (Live の Insert Silence)。`len <= 0` なら `None`。
    pub fn insert_time(&mut self, at: f64, len: f64) -> Option<Ripple> {
        self.paste_time_range(at, &TimeRangeCopy { span_beats: len, ..Default::default() }, true)
    }

    /// `at` でノートが割れ、その後ろの片を `linked` (この後に content を共有したまま置くクリップ) の窓が鳴らすことになる
    /// クリップの content を、割る前に分ける。これから置くクリップも共有相手の 1 つで、割る前のまま鳴らす —
    /// [`Self::cut_clip_contents`] は曲にもう居るクリップしか数えない。一緒に割れるクリップどうしは同じ中身を見たまま。
    fn unshare_cut_notes(&mut self, at: f64, linked: &[(u32, Clip)]) {
        let mut cut: std::collections::BTreeMap<ContentId, Vec<ClipKey>> = std::collections::BTreeMap::new();
        for (key, c) in self.clips_crossing(&[at]) {
            let beat = c.song_to_content_beat(at);
            // 割れるのは、このクリップの窓の中で始まるノートだけ (`Self::cut_clip_contents` と同じ)。
            let splits_notes = self.clip_contents.get(&c.content_id).and_then(ClipContent::notes).is_some_and(|notes| {
                note_cuts(notes, &[beat]).iter().any(|cut| c.window_has_onset(cut.start))
            });
            if splits_notes && linked.iter().any(|(_, l)| l.content_id == c.content_id && l.window_has_onset(beat)) {
                cut.entry(c.content_id).or_default().push(key);
            }
        }
        for (shared, keys) in cut {
            let own = self.fork_content(shared);
            for key in keys {
                if let Some(clip) = self.clip_by_key_mut(key) {
                    clip.content_id = own;
                }
            }
        }
    }

    /// `copy` を `at` に**時間ごと**貼る (Live の Paste Time)。`copy.span_beats` の空き時間を
    /// 差し込んでから中身を置く。`same_project` なら現存する content を共有 (linked)、
    /// そうでなければ写しから作る。宛先のトラック / レーンが無い中身は落とす。
    pub fn paste_time_range(
        &mut self,
        at: f64,
        copy: &TimeRangeCopy,
        same_project: bool,
    ) -> Option<Ripple> {
        let len = copy.span_beats;
        if !(len.is_finite() && len > 0.0 && at.is_finite() && at >= 0.0) {
            return None;
        }
        if same_project {
            self.unshare_cut_notes(at, &copy.clips);
        }
        Some(self.ripple(Ripple::Insert { at, len }, |song| song.fill_time(at, copy, same_project)))
    }

    /// 空けた時間へ `copy` の中身を置く ([`Song::paste_time_range`])。
    fn fill_time(&mut self, at: f64, copy: &TimeRangeCopy, same_project: bool) {
        // 別プロジェクトからなら媒体を先に取り込む (content の source_id を張り替える)。
        let media_remap =
            if same_project { MediaRemap::default() } else { self.import_media(&copy.media) };
        let mut remap: HashMap<ContentId, ContentId> = HashMap::new();
        let mut resolve = |song: &mut Song, cid: ContentId| -> Option<ContentId> {
            if let Some(&new) = remap.get(&cid) {
                return Some(new);
            }
            let new = if same_project && song.clip_contents.contains_key(&cid) {
                cid
            } else if let Some((content, name)) = copy.contents.get(&cid) {
                song.import_content(content, name.clone(), &media_remap, |song, id| song.kept_track(same_project, id))
            } else if same_project {
                // 写しにも現物にも無い (未採番 content の手組み Song 等)。 同じプロジェクト
                // なら id をそのまま共有する (旧 `duplicate_section` と同じ)。
                cid
            } else {
                return None;
            };
            remap.insert(cid, new);
            Some(new)
        };
        // r.md #159: 貼った箱は写しの系統ごとに新しい系統になる。貼ったクリップの記録も同じ表で付け替える
        // (表に無い系統 = 範囲の外の箱の下で書いた記録は捨てる)。貼った区間は元と同じ音で鳴り、以後は独立する。
        let lineages = self.push_chords_at(at, &copy.chords);
        let mut pasted = PastedClips::default();
        for (tid, c) in &copy.clips {
            let Some(content_id) = resolve(self, c.content_id) else { continue };
            let chord_basis = c.chord_basis.relineaged(&lineages);
            let clip = Clip { id: 0, start_beat: at + c.start_beat, content_id, chord_basis, ..c.clone() };
            let key = |clip_id| ClipKey { track_id: *tid, clip_id };
            pasted.clips.extend(self.place_clip(*tid, clip).map(|id| (key(c.id), key(id))));
        }
        for (tid, lid, c) in &copy.automation {
            let Some(content_id) = resolve(self, c.content_id) else { continue };
            let Some(lane) = self.automation_lane_by_key_mut(*tid, *lid) else { continue };
            let id = lane.place_clip(AutomationClip { id: 0, start_beat: at + c.start_beat, content_id, ..c.clone() });
            let key = |clip| AutomationClipKey { track: *tid, lane: *lid, clip };
            pasted.automation.push((key(c.id), key(id)));
        }
        if same_project {
            for s in &copy.shots {
                let id = if s.id == 0 { 0 } else { self.alloc_shot_id() };
                let shot = Shot { id, ..s.clone().pasted(self, copy, at, &pasted) };
                self.camera.shots.push(shot);
            }
        }
        for sc in &copy.scale_changes {
            self.set_scale_from(ScaleChange { beat: sc.beat + at, ..*sc });
        }
        for s in &copy.sections {
            let id = self.alloc_section_id();
            self.sections.push(Section { id, start_beat: s.start_beat + at, ..s.clone() });
        }
    }

    /// `[a, b)` を直後 (`b`) に時間ごと複製する (Live の Duplicate Time)。
    pub fn duplicate_time_range(&mut self, a: f64, b: f64) -> Option<Ripple> {
        self.duplicate_range_to(a, b, b)
    }

    /// `[a, b)` の写しを `at` に時間ごと差し込む。
    pub(super) fn duplicate_range_to(&mut self, a: f64, b: f64, at: f64) -> Option<Ripple> {
        if !is_time_range(a, b) || !at.is_finite() || at < 0.0 {
            return None;
        }
        // 写しは、差し込む所で割った後に取る。割ると中身を分けることがあり、先に取った写しは元のクリップでなく、そのリンク先と
        // つながる。
        self.split_time_at(&[at]);
        let copy = self.copy_time_range(a, b)?;
        self.paste_time_range(at, &copy, true)
    }
}

/// レーンのクリップを `[a, b)` に詰めて `out.automation` へ積む ([`Song::copy_time_range`])。
fn crop_automation_lane(
    lane: &AutomationLane,
    track_id: u32,
    a: f64,
    b: f64,
    out: &mut TimeRangeCopy,
    need: &mut Vec<ContentId>,
) {
    for mut cropped in lane.clips.iter().filter_map(|c| c.piece(a, b)) {
        cropped.start_beat = (cropped.start_beat - a).max(0.0);
        need.push(cropped.content_id);
        out.automation.push((track_id, lane.id, cropped));
    }
}
