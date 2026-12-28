//! 時間範囲操作 — Live の "…Time" コマンド群 (`docs/plan_time_ops.md`) の Song 側プリミティブ。
//! **全トラック縦断**で時間そのものを削除 / 挿入 / 複製し、以降を ripple で詰める / 押し出す。
//!
//! Arranger セクションの範囲削除 / 複製 (`delete_section_range` / `duplicate_section`) も
//! ここの [`Song::delete_time_range`] / [`Song::paste_time_range`] を通る (時間を動かす
//! 規則は 1 本)。
//!
//! セクション帯の規則 (Studio One 流):
//! - 削除範囲に完全に入る帯は消え、範囲をまたぐ帯は重なりぶん縮む。
//! - 挿入点をまたぐ帯は挿入ぶん伸びる (帯の中に時間を差し込んだ = その帯が長くなる)。
//! - 複製 / 貼り付けで運ぶ帯は、範囲に完全に入っていたものだけ (新 id で置く)。
//!
//! カメラのショットは「次のショットまで一定の値」とみなす: 境目で割ってから動かし、残った時刻の見た目を保つ
//! (`docs/plan_daw_screen_mv.md` §5.2)。割って置いた写しのうち絵の変わらないものは最後に取り除く。

use super::{MediaManifest, MediaRemap};
use super::*;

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
        if !self.span_beats.is_finite() || self.span_beats <= 0.0 {
            return None;
        }
        let ok = |start: f64, len: f64, off: f64| {
            start.is_finite() && start >= 0.0 && len.is_finite() && len > 0.0 && off.is_finite()
        };
        self.clips
            .retain_mut(|(_, c)| ok(c.start_beat, c.length_beats, c.content_offset_beats) && c.sanitize());
        self.contents.values_mut().filter_map(|(c, _)| c.text_mut()).for_each(TextContent::sanitize);
        self.automation
            .retain(|(_, _, c)| ok(c.start_beat, c.length_beats, c.content_offset_beats));
        self.scale_changes.retain(|sc| sc.beat.is_finite() && sc.beat >= 0.0);
        self.sections.retain(|s| ok(s.start_beat, s.len_beats, 0.0));
        self.chords.retain(|c| ok(c.start_beat, c.len_beats, 0.0));
        let mut camera = CameraTrack { shots: self.shots };
        camera.sanitize();
        camera.shots.retain(|s| s.start_beat < self.span_beats);
        self.shots = camera.shots;
        for c in &mut self.chords {
            c.chord = c.chord.sanitized();
        }
        Some(self)
    }
}

/// [`Song::paste_time_range`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct PastedTime {
    /// 差し込みで適用した ripple (Song の外の時間位置の追従用)。
    pub ripple: Ripple,
    /// 貼ったセクション帯の新 id (`copy.sections` と同順)。
    pub section_ids: Vec<u32>,
}

impl Song {
    /// `[a, b)` の中身を写す (Song は変えない)。範囲からはみ出すクリップは窓を範囲に
    /// 詰める (content は触らない)。`b <= a` なら `None`。
    #[must_use]
    pub fn copy_time_range(&self, a: f64, b: f64) -> Option<TimeRangeCopy> {
        if !a.is_finite() || !b.is_finite() || b <= a {
            return None;
        }
        let mut out = TimeRangeCopy { span_beats: b - a, ..Default::default() };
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
        out.scale_changes = self
            .scale_changes
            .iter()
            .filter(|sc| beat_in_span(sc.beat, a, b))
            .map(|sc| ScaleChange { beat: (sc.beat - a).max(0.0), ..*sc })
            .collect();
        out.sections = self
            .sections
            .iter()
            .filter(|s| at_or_after(s.start_beat, a) && at_or_after(b, s.end_beat()))
            .map(|s| Section { start_beat: (s.start_beat - a).max(0.0), ..s.clone() })
            .collect();
        out.chords = self.chords_cropped(a, b);
        let mut camera = self.camera.clone();
        camera.split_at(self, a, || 0);
        camera.split_at(self, b, || 0);
        out.shots = camera
            .shots
            .into_iter()
            .filter(|s| beat_in_span(s.start_beat, a, b))
            .map(|s| Shot { start_beat: (s.start_beat - a).max(0.0), ..s })
            .collect();
        Some(out)
    }

    /// `[a, b)` の時間を全トラックから取り除いて詰める (Live の Delete Time / Cut Time)。
    /// 境界で窓を割ってから範囲内の全 content を消し、`b` 以降を `-(b - a)` ripple する。
    /// セクション帯は完全に入るものが消え、またぐものが重なりぶん縮む。
    /// 何もしなかったら `None`。
    pub fn delete_time_range(&mut self, a: f64, b: f64) -> Option<Ripple> {
        if !a.is_finite() || !b.is_finite() || b <= a {
            return None;
        }
        let len = b - a;
        let made = self.split_shots_at(&[0.0, a, b]);
        self.split_clips_at(a);
        self.split_clips_at(b);
        self.split_chords_at(a);
        self.split_chords_at(b);
        let in_range = |s: f64| beat_in_span(s, a, b);
        self.chords.retain(|c| !in_range(c.start_beat));
        self.camera.shots.retain(|s| !in_range(s.start_beat));
        for t in &mut self.tracks {
            t.clips.retain(|c| !in_range(c.start_beat));
            for lane in &mut t.automation_lanes {
                lane.clips.retain(|c| !in_range(c.start_beat));
            }
        }
        for lane in &mut self.song_lanes {
            lane.clips.retain(|c| !in_range(c.start_beat));
        }
        self.scale_changes.retain(|sc| !in_range(sc.beat));
        // セクション帯: 範囲との重なりを引く (完全に入る帯は長さ 0 → 消える)。
        for s in &mut self.sections {
            let (s0, s1) = (s.start_beat, s.start_beat + s.len_beats);
            let n0 = if s0 < a { s0 } else { (s0 - len).max(a) };
            let n1 = if s1 <= a {
                s1
            } else if s1 <= b {
                a
            } else {
                s1 - len
            };
            s.start_beat = n0;
            s.len_beats = (n1 - n0).max(0.0);
        }
        self.sections.retain(|s| s.len_beats > BEAT_EPS);
        let close = self.ripple_timeline_with(b, -len, false);
        self.drop_redundant_shots(&made);
        self.ensure_scale_changes_sorted();
        self.normalize_sections();
        Some(close)
    }

    /// `at` に `len` 拍の空き時間を差し込む (Live の Insert Silence / 貼り付けの前段)。
    /// `at` をまたぐ窓は割り、以降を `+len` ripple する。`at` をまたぐセクション帯は
    /// `len` ぶん伸びる。`len <= 0` なら `None`。
    pub fn insert_time(&mut self, at: f64, len: f64) -> Option<Ripple> {
        let (open, made) = self.open_time(at, len, &[])?;
        self.drop_redundant_shots(&made);
        Some(open)
    }

    /// [`Song::insert_time`] の本体。割って置いたカメラのショットの id も返す — 貼り付けは、空けた所へショットを置いて
    /// からでないと、どれが要らないか決められない。`linked` は、この後に content を共有したまま置くクリップ
    /// ([`Self::unshare_cut_notes`])。
    fn open_time(&mut self, at: f64, len: f64, linked: &[(u32, Clip)]) -> Option<(Ripple, Vec<u32>)> {
        if !len.is_finite() || len <= 0.0 || !at.is_finite() || at < 0.0 {
            return None;
        }
        let made = self.split_shots_at(&[0.0, at]);
        self.unshare_cut_notes(at, linked);
        self.split_clips_at(at);
        self.split_chords_at(at);
        for s in &mut self.sections {
            if cuts_span(at, s.start_beat, s.end_beat()) {
                s.len_beats += len;
            }
        }
        let open = self.ripple_timeline(at, len);
        self.normalize_sections();
        Some((open, made))
    }

    /// `at` でノートが割れ、その後ろの片を `linked` の窓が鳴らすことになるクリップの content を、割る前に分ける。
    /// これから置くクリップも共有相手の 1 つで、割る前のまま鳴らす — [`Self::split_clips_at`] の copy-on-write は
    /// 曲にもう居るクリップしか数えない。
    fn unshare_cut_notes(&mut self, at: f64, linked: &[(u32, Clip)]) {
        let mut cut: Vec<(ClipKey, ContentId)> = Vec::new();
        for track in &self.tracks {
            for c in track.clips.iter().filter(|c| cuts_span(at, c.start_beat, c.start_beat + c.length_beats)) {
                let beat = c.song_to_content_beat(at);
                let splits_notes = matches!(
                    self.clip_contents.get(&c.content_id),
                    Some(content @ ClipContent::Midi(_)) if Self::content_crosses(content, beat)
                );
                if splits_notes && linked.iter().any(|(_, l)| l.content_id == c.content_id && l.window_has_onset(beat)) {
                    cut.push((ClipKey { track_id: track.id, clip_id: c.id }, c.content_id));
                }
            }
        }
        for (key, shared) in cut {
            let own = self.fork_content(shared);
            if let Some(clip) = self.clip_by_key_mut(key) {
                clip.content_id = own;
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
    ) -> Option<PastedTime> {
        let linked: &[(u32, Clip)] = if same_project { &copy.clips } else { &[] };
        let (ripple, mut made) = self.open_time(at, copy.span_beats, linked)?;
        if same_project {
            for s in &copy.shots {
                let id = self.alloc_shot_id();
                if s.id == 0 {
                    made.push(id);
                }
                self.camera.shots.push(Shot { id, start_beat: at + s.start_beat, ..s.clone() });
            }
            self.camera.sort();
        }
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
        for (tid, c) in &copy.clips {
            let Some(content_id) = resolve(self, c.content_id) else { continue };
            let chord_basis = c.chord_basis.relineaged(&lineages);
            self.place_clip(*tid, Clip { id: 0, start_beat: at + c.start_beat, content_id, chord_basis, ..c.clone() });
        }
        for (tid, lid, c) in &copy.automation {
            let Some(content_id) = resolve(self, c.content_id) else { continue };
            let Some(lane) = self.automation_lane_by_key_mut(*tid, *lid) else { continue };
            let id = lane.alloc_clip_id();
            lane.clips.push(AutomationClip {
                id,
                start_beat: at + c.start_beat,
                content_id,
                ..c.clone()
            });
        }
        for sc in &copy.scale_changes {
            self.scale_changes.push(ScaleChange { beat: sc.beat + at, ..*sc });
        }
        let mut section_ids = Vec::with_capacity(copy.sections.len());
        for s in &copy.sections {
            let id = self.alloc_section_id();
            section_ids.push(id);
            self.sections.push(Section { id, start_beat: s.start_beat + at, ..s.clone() });
        }
        self.drop_redundant_shots(&made);
        self.ensure_scale_changes_sorted();
        self.ensure_automation_points_sorted();
        self.normalize_sections();
        self.normalize_chords();
        Some(PastedTime { ripple, section_ids })
    }

    /// `[a, b)` を直後 (`b`) に時間ごと複製する (Live の Duplicate Time)。
    pub fn duplicate_time_range(&mut self, a: f64, b: f64) -> Option<Ripple> {
        let copy = self.copy_time_range(a, b)?;
        self.paste_time_range(b, &copy, true).map(|p| p.ripple)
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
