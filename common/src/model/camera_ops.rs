//! カメラのレーンのロジック: 追従の式、効いているショット、時間操作での割り方 (`docs/plan_daw_screen_mv.md` §5.2 / §5.3)。
//!
//! 型 (`camera.rs`) と違い wire に載らないので `common/build.rs` の `WIRE_SOURCES` 対象外。

use super::{
    AutomationClipKey, CameraTrack, ClipKey, FollowMode, Ripple, Shot, ShotAutomationClip, ShotClip, ShotClipEditor,
    ShotLook, ShotSelection, ShotSpan, Song, TimeRangeCopy, TimeSelection, at_or_after, beat_in_span,
};
use crate::timing::MAX_SONG_BEATS;

/// 時間ごと貼ったクリップの `(写し元, 貼った先)`。
#[derive(Default)]
pub(super) struct PastedClips {
    pub clips: Vec<(ClipKey, ClipKey)>,
    pub automation: Vec<(AutomationClipKey, AutomationClipKey)>,
}

/// これより近い 2 つの時刻は同じとみなす (拍)。秒から換算した時刻とも比べるので、[`super::BEAT_EPS`] より粗い。
const SAME_TIME: f64 = 1e-6;

fn same_time(a: f64, b: f64) -> bool {
    (a - b).abs() < SAME_TIME
}

/// 追従する左端。**時刻だけで決まる** (直前の左端に依らない) ので、途中から再生した画面と頭から通した書き出しが同じ絵に
/// なる。0 での下限は付けない — ページの区切りを保ったままショットを割るのに、負の左端が要る。
/// ページの頭ちょうどのコマの時刻は、秒からの換算で僅かに手前へずれうる ([`SAME_TIME`] までは同じ時刻とみなす。
/// しないと、頭の 1 コマだけ 1 ページ前が映る)。
fn follow_left(mode: FollowMode, pos: f64, stored_left: f64, page_basis: f64, visible: f64) -> f64 {
    match mode {
        FollowMode::Off => stored_left,
        FollowMode::Scroll => pos - visible * 0.5,
        FollowMode::Page if visible > 0.0 => page_basis + ((pos - page_basis + SAME_TIME) / visible).floor() * visible,
        FollowMode::Page => stored_left,
    }
}

/// クリップのエディタの左端。式は [`follow_left`] と同じで、ページの区切りは常に保存した左端から数える。`pos` は再生位置
/// (鳴っていないセルは `None`)、`window` は出しているクリップの範囲で、どれも `span` を絶対拍にした軸。全体が見えている間と
/// クリップに入る前は動かさず、過ぎたら最後の位置で止まる。
#[must_use]
pub fn editor_left(mode: FollowMode, pos: Option<f64>, stored: f64, visible: f64, window: (f64, f64)) -> f64 {
    let (lo, hi) = window;
    match pos {
        Some(p) if visible < hi - lo && p + SAME_TIME >= lo => {
            // 終わりちょうどは最後のページに含める。
            let p = p.min(hi - 2.0 * SAME_TIME);
            follow_left(mode, p, stored, stored, visible).max(if mode == FollowMode::Off { stored } else { lo })
        }
        _ => stored,
    }
}

impl ShotClip {
    #[must_use]
    pub fn is_cell(self) -> bool {
        matches!(self, Self::Cell(_))
    }

    /// 頭が `head` 拍のショットから見た `key`。
    #[must_use]
    pub fn new(song: &Song, key: ClipKey, head: f64) -> Self {
        if song.is_session_clip(key) {
            return Self::Cell(key);
        }
        if Self::AtHead(key.track_id).resolve(song, head) == Some(key) { Self::AtHead(key.track_id) } else { Self::Clip(key) }
    }

    /// 指しているクリップ。もう無ければ `None`。
    #[must_use]
    pub fn resolve(self, song: &Song, head: f64) -> Option<ClipKey> {
        match self {
            Self::AtHead(track_id) => song
                .track_by_id(track_id)?
                .clips
                .iter()
                .find(|c| covers(c.start_beat, c.length_beats, head))
                .map(|c| ClipKey { track_id, clip_id: c.id }),
            Self::Clip(key) | Self::Cell(key) => song.clip_by_key(key).map(|_| key),
        }
    }
}

impl ShotAutomationClip {
    #[must_use]
    pub fn is_cell(self) -> bool {
        matches!(self, Self::Cell(_))
    }

    /// 頭が `head` 拍のショットから見た `key`。
    #[must_use]
    pub fn new(song: &Song, key: AutomationClipKey, head: f64) -> Self {
        let lane = key.lane_key();
        if song.is_session_automation_clip(key) {
            return Self::Cell(key);
        }
        if Self::AtHead(lane).resolve(song, head) == Some(key) { Self::AtHead(lane) } else { Self::Clip(key) }
    }

    /// 指しているクリップ。もう無ければ `None`。
    #[must_use]
    pub fn resolve(self, song: &Song, head: f64) -> Option<AutomationClipKey> {
        match self {
            Self::AtHead(k) => song
                .automation_lane_by_key(k.track, k.lane)?
                .clips
                .iter()
                .find(|c| covers(c.start_beat, c.length_beats, head))
                .map(|c| AutomationClipKey { track: k.track, lane: k.lane, clip: c.id }),
            Self::Clip(key) | Self::Cell(key) => {
                song.automation_lane_by_key(key.track, key.lane)?.clip_by_id(key.clip).map(|_| key)
            }
        }
    }
}

fn covers(start: f64, len: f64, beat: f64) -> bool {
    (start - SAME_TIME..start + len - SAME_TIME).contains(&beat)
}

impl ShotClipEditor {
    #[must_use]
    pub fn span(&self) -> ShotSpan {
        match self {
            Self::PianoRoll { span, .. } | Self::Audio { span, .. } | Self::Automation { span, .. } => *span,
        }
    }

    fn span_mut(&mut self) -> &mut ShotSpan {
        match self {
            Self::PianoRoll { span, .. } | Self::Audio { span, .. } | Self::Automation { span, .. } => span,
        }
    }

    /// ショットの頭に掛かっていないアレンジのクリップを出しているか。
    fn shows_clip_off_head(&self) -> bool {
        matches!(
            self,
            Self::PianoRoll { clip: ShotClip::Clip(_), .. }
                | Self::Audio { clip: ShotClip::Clip(_), .. }
                | Self::Automation { clip: ShotAutomationClip::Clip(_), .. }
        )
    }

    /// ショットの頭に掛かっていないアレンジのクリップを出していれば、その開始拍。
    fn clip_off_head(&self, song: &Song) -> Option<f64> {
        match *self {
            Self::PianoRoll { clip: ShotClip::Clip(key), .. } | Self::Audio { clip: ShotClip::Clip(key), .. } => {
                Some(song.clip_by_key(key)?.start_beat)
            }
            Self::Automation { clip: ShotAutomationClip::Clip(key), .. } => {
                Some(song.automation_lane_by_key(key.track, key.lane)?.clip_by_id(key.clip)?.start_beat)
            }
            _ => None,
        }
    }

    /// 頭に掛かっていないアレンジのクリップを出していて、それが写し元なら、貼った方を出す。出し替えたら `true`。
    fn show_pasted(&mut self, pasted: &PastedClips) -> bool {
        fn swap<K: PartialEq + Copy>(key: &mut K, pasted: &[(K, K)]) -> bool {
            let to = pasted.iter().find(|(from, _)| from == key).map(|&(_, to)| to);
            to.is_some_and(|to| {
                *key = to;
                true
            })
        }
        match self {
            Self::PianoRoll { clip: ShotClip::Clip(key), .. } | Self::Audio { clip: ShotClip::Clip(key), .. } => {
                swap(key, &pasted.clips)
            }
            Self::Automation { clip: ShotAutomationClip::Clip(key), .. } => swap(key, &pasted.automation),
            _ => false,
        }
    }

    /// 頭が `from` のショットの中身を、頭が `to` のショットへ移す (指すクリップも見える範囲も変わらない)。
    fn rebase(&mut self, song: &Song, from: f64, to: f64) {
        let cell = match self {
            Self::PianoRoll { clip, .. } | Self::Audio { clip, .. } => {
                if let Some(key) = clip.resolve(song, from) {
                    *clip = ShotClip::new(song, key, to);
                }
                clip.is_cell()
            }
            Self::Automation { clip, .. } => {
                if let Some(key) = clip.resolve(song, from) {
                    *clip = ShotAutomationClip::new(song, key, to);
                }
                clip.is_cell()
            }
        };
        if !cell {
            self.span_mut().left_beats += from - to;
        }
    }

    fn is_sane(&self) -> bool {
        let span = |s: &ShotSpan| {
            s.left_beats.abs() <= MAX_SONG_BEATS && s.visible_beats > 0.0 && s.visible_beats <= MAX_SONG_BEATS
        };
        match self {
            Self::PianoRoll { span: s, visible_pitches, .. } => {
                span(s) && visible_pitches.is_finite() && *visible_pitches > 0.0
            }
            Self::Audio { span: s, .. } | Self::Automation { span: s, .. } => span(s),
        }
    }
}

impl ShotLook {
    /// アレンジの左端 (追従方式で動くので呼び手が決める) 以外の「頭からの差」を、頭が `from` のショットから `to` へ移す。
    fn rebase(&mut self, song: &Song, from: f64, to: f64) {
        if let Some(sel) = &mut self.selection {
            sel.start_beats += from - to;
            sel.end_beats += from - to;
        }
        if let Some(e) = &mut self.clip_editor {
            e.rebase(song, from, to);
        }
    }

    /// 引き算の丸めの分だけ違う拍を `other` に揃える (揃えてから `==` で比べる)。
    fn snap_beats_to(&mut self, other: &ShotLook) {
        let snap = |a: &mut f64, b: f64| {
            if same_time(*a, b) {
                *a = b;
            }
        };
        if let (Some(a), Some(b)) = (&mut self.selection, &other.selection) {
            snap(&mut a.start_beats, b.start_beats);
            snap(&mut a.end_beats, b.end_beats);
        }
        if let (Some(a), Some(b)) = (&mut self.clip_editor, &other.clip_editor) {
            let left = b.span().left_beats;
            snap(&mut a.span_mut().left_beats, left);
        }
    }

    /// `head` 拍を頭にしたショットの選択。
    #[must_use]
    pub fn time_selection(&self, head: f64) -> Option<TimeSelection> {
        let s = self.selection.as_ref()?;
        TimeSelection::new((head + s.start_beats).max(0.0), head + s.end_beats, s.lanes.clone())
    }
}

impl Shot {
    /// 保存した左端 (song 絶対拍)。
    #[must_use]
    pub fn stored_left(&self) -> f64 {
        self.start_beat + self.look.left_beats
    }

    /// 頭が、保存した画面の中にあるか。
    fn shows_head(&self, visible: f64) -> bool {
        let left = self.stored_left();
        (left - SAME_TIME..left + visible).contains(&self.start_beat)
    }

    /// ページの区切りの基準。頭が保存した画面の中にあればその画面を 1 ページ目にし、外なら頭から数える。
    fn page_basis(&self, visible: f64) -> f64 {
        if self.shows_head(visible) { self.stored_left() } else { self.start_beat }
    }

    /// 時刻 `beat` の左端 ([`follow_left`]、下限なし)。`visible` は実際に見えている拍数。
    #[must_use]
    pub fn left_at(&self, beat: f64, visible: f64) -> f64 {
        follow_left(self.look.follow, beat, self.stored_left(), self.page_basis(visible), visible)
    }

    /// 時間を `r` のとおりに動かす (`song` は動かす前)。
    pub(super) fn ripple(&mut self, song: &Song, r: Ripple) {
        let clip = self.look.clip_editor.as_ref().and_then(|e| e.clip_off_head(song));
        let clip_moved = clip.map_or(0.0, |start| r.position(start) - start);
        self.follow(|beat| r.position(beat), |start, end| r.span(start, end), clip_moved);
    }

    /// 写し `copy` のショットを、拍 `at` に時間ごと貼った後の曲 `song` に置く形にする (id はそのまま)。写した範囲の中のものは
    /// 貼った方を、外のものは差し込みで動いた先を指す。
    pub(super) fn pasted(mut self, song: &Song, copy: &TimeRangeCopy, at: f64, pasted: &PastedClips) -> Self {
        let (a, len) = (copy.from_beat, copy.span_beats);
        let (b, r) = (a + len, Ripple::Insert { at, len });
        let clip_moved = self.look.clip_editor.as_mut().map_or(0.0, |editor| {
            if editor.show_pasted(pasted) {
                return at - a;
            }
            let pushed = editor.clip_off_head(song).is_some_and(|start| at_or_after(start, at + len));
            if pushed { len } else { 0.0 }
        });
        self.start_beat += a;
        self.follow(
            |beat| if beat_in_span(beat, a, b) { at + (beat - a) } else { r.position(beat) },
            |start, end| {
                let inside = at_or_after(start, a) && at_or_after(b, end);
                if inside { Some((at + (start - a), at + (end - a))) } else { r.span(start, end) }
            },
            clip_moved,
        );
        self
    }

    /// 頭を `position` の行き先へ移す。見た目の中の拍は頭からの差なので、頭と、指すもの (選択・追従しない左端・頭に掛かって
    /// いない開いたクリップ) の動く量が違えば差を直し、同じものを指し続ける。`clip_moved` はそのクリップの動いた量。
    fn follow(
        &mut self,
        position: impl Fn(f64) -> f64,
        span: impl Fn(f64, f64) -> Option<(f64, f64)>,
        clip_moved: f64,
    ) {
        let head = self.start_beat;
        let to = position(head);
        // 頭が見えている画面は頭と一緒に動き、見えていなければ左端に居たものに付いていく。
        if self.look.follow == FollowMode::Off && !self.shows_head(self.look.visible_beats) {
            self.look.left_beats = position(self.stored_left()) - to;
        }
        self.look.selection = self.look.selection.take().and_then(|s| {
            let (start, end) = span(head + s.start_beats, head + s.end_beats)?;
            Some(ShotSelection { start_beats: start - to, end_beats: end - to, ..s })
        });
        if let Some(editor) = &mut self.look.clip_editor
            && editor.shows_clip_off_head()
        {
            editor.span_mut().left_beats += clip_moved - (to - head);
        }
        self.start_beat = to;
    }

    /// 時刻と寸法が使える値か (壊れたファイル / clipboard の信頼境界)。
    fn is_sane(&self) -> bool {
        let l = &self.look;
        (0.0..=MAX_SONG_BEATS).contains(&self.start_beat)
            && l.left_beats.abs() <= MAX_SONG_BEATS
            && l.visible_beats > 0.0
            && l.visible_beats <= MAX_SONG_BEATS
            && [l.row_h, l.header_w, l.inspector_w, l.master_panel_w].iter().all(|v| v.is_finite())
            && l.top_row.is_none_or(|(_, f)| f.is_finite())
            && l.track_row_h.iter().all(|(_, h)| h.is_finite())
            && l.lane_row_h.iter().all(|(_, h)| h.is_finite())
            && l.master_panel_sections.iter().all(|h| h.is_finite())
            && [l.inspector_scroll, l.audio_editor_gain, l.launcher.width, l.launcher.scene_col_w, l.launcher.scroll_scene]
                .iter()
                .all(|v| v.is_finite())
            && l.mixer.left_column.is_none_or(|(_, f)| f.is_finite())
            && l.selection.as_ref().is_none_or(|s| s.start_beats.abs() <= MAX_SONG_BEATS && s.end_beats.abs() <= MAX_SONG_BEATS)
            && l.clip_editor.as_ref().is_none_or(ShotClipEditor::is_sane)
            && l.device_windows.iter().all(|w| [w.x, w.y, w.scale].iter().all(|v| v.is_finite()))
    }

    /// `next` へ切り替えても絵が変わらないか (`next` の頭より後ろで、`self` を続けた絵と同じ)。
    fn continues_into(&self, next: &Shot, song: &Song) -> bool {
        let mut look = ShotLook { left_beats: next.look.left_beats, ..self.look.clone() };
        look.rebase(song, self.start_beat, next.start_beat);
        look.snap_beats_to(&next.look);
        let same_look = look == next.look;
        same_look
            && match self.look.follow {
                FollowMode::Scroll => true,
                FollowMode::Off => same_time(self.stored_left(), next.stored_left()),
                FollowMode::Page => {
                    let v = self.look.visible_beats;
                    let pages = (self.page_basis(v) - next.page_basis(v)) / v;
                    same_time(pages * v, pages.round() * v)
                }
            }
    }
}

impl CameraTrack {
    /// 時刻 `beat` に効いているショット。最初のショットより前は最初のショット。
    #[must_use]
    pub fn shot_at(&self, beat: f64) -> Option<&Shot> {
        self.shots.iter().rev().find(|s| s.start_beat <= beat + SAME_TIME).or_else(|| self.shots.first())
    }

    /// 時刻 `beat` ちょうどに頭があるショット。
    #[must_use]
    pub fn shot_starting_at(&self, beat: f64) -> Option<&Shot> {
        self.shots.iter().find(|s| same_time(s.start_beat, beat))
    }

    #[must_use]
    pub fn shot_by_id(&self, id: u32) -> Option<&Shot> {
        self.shots.iter().find(|s| s.id == id)
    }

    #[must_use]
    pub fn shot_by_id_mut(&mut self, id: u32) -> Option<&mut Shot> {
        self.shots.iter_mut().find(|s| s.id == id)
    }

    /// ショットを置く。同じ時刻にあれば見た目だけを差し替える (id と名前は残す)。
    pub fn put(&mut self, shot: Shot) {
        if let Some(old) = self.shots.iter_mut().find(|s| same_time(s.start_beat, shot.start_beat)) {
            old.look = shot.look;
            return;
        }
        self.shots.push(shot);
        self.sort();
    }

    /// 触ったパラメータの値を覚えるために隠して作ったレーンを、どのショットでも隠しておく。
    pub fn hide_lane(&mut self, lane: super::AutomationLaneKey) {
        for s in &mut self.shots {
            if let Err(i) = s.look.hidden_automation_lanes.binary_search(&lane) {
                s.look.hidden_automation_lanes.insert(i, lane);
            }
        }
    }

    /// 隠しているレーンのうち `exists` でないものを、どのショットからも外す。
    pub(super) fn retain_hidden_lanes(&mut self, exists: impl Fn(super::AutomationLaneKey) -> bool) {
        for s in &mut self.shots {
            s.look.hidden_automation_lanes.retain(|&key| exists(key));
        }
    }

    pub(super) fn sort(&mut self) {
        self.shots.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    }

    /// `at` でショットを割る (絵は変わらない)。置いた写しの id は 0。既に頭があれば何も置かず、その頭を `at` に揃える
    /// (後段の「範囲に入るか」の判定が丸めで食い違わないように)。
    pub(super) fn split_at(&mut self, song: &Song, at: f64) {
        if let Some(s) = self.shots.iter_mut().find(|s| same_time(s.start_beat, at)) {
            s.start_beat = at;
            return;
        }
        let Some(mut copy) = self.shot_at(at).cloned() else { return };
        copy.look.left_beats = copy.left_at(at, copy.look.visible_beats) - at;
        copy.look.rebase(song, copy.start_beat, at);
        copy.start_beat = at;
        copy.id = 0;
        self.shots.push(copy);
        self.sort();
    }

    /// 時間操作が割って置いた写し (id 0) のうち、あっても絵が変わらないものを取り除く。人が置いたショットは消さない。
    fn drop_redundant(&mut self, song: &Song) {
        let mut i = 1;
        while i < self.shots.len() {
            if self.shots[i].id == 0 && self.shots[i - 1].continues_into(&self.shots[i], song) {
                self.shots.remove(i);
            } else {
                i += 1;
            }
        }
        // 先頭の写しは、次のショットが「最初より前」も受け持つので、同じ絵なら要らない。
        if let [first, second, ..] = self.shots.as_slice()
            && first.id == 0
            && first.continues_into(second, song)
        {
            self.shots.remove(0);
        }
    }

    /// 読み込みの信頼境界: 非有限の時刻と、壊れた寸法を持つショットを落とし、並びと「同じ時刻に 1 つ」を戻す。冪等。
    pub(super) fn sanitize(&mut self) {
        self.shots.retain(Shot::is_sane);
        for s in &mut self.shots {
            s.look.panels = s.look.panels.sanitized();
            s.look.hidden_automation_lanes.sort_unstable();
            if let Some((_, frac)) = &mut s.look.top_row {
                *frac = frac.clamp(0.0, 1.0);
            }
        }
        self.sort();
        // 残すのは後ろ — `shot_at` が選ぶ方。
        self.shots.dedup_by(|later, kept| {
            let same = same_time(later.start_beat, kept.start_beat);
            if same {
                std::mem::swap(later, kept);
            }
            same
        });
    }
}

impl Song {
    /// ショットの頭を `beat` へ動かす。見せる絵 (曲のどこか・どのクリップか) は変わらず、切り替わる時刻だけが変わる。
    /// 動かした先に別のショットがあれば、それを置き換える。
    pub fn move_shot(&mut self, id: u32, beat: f64) -> bool {
        let beat = beat.clamp(0.0, MAX_SONG_BEATS);
        let mut camera = std::mem::take(&mut self.camera);
        let shot = camera.shots.iter_mut().find(|s| s.id == id && !same_time(s.start_beat, beat));
        let moved = shot.is_some();
        if let Some(s) = shot {
            s.look.left_beats += s.start_beat - beat;
            s.look.rebase(self, s.start_beat, beat);
            s.start_beat = beat;
            camera.shots.retain(|o| o.id == id || !same_time(o.start_beat, beat));
            camera.sort();
        }
        self.camera = camera;
        moved
    }

    /// 時間を動かす前に、カメラのショットを `cuts` で割る (ショットが無ければ何もしない)。曲の頭でも割る: 最初のショットが
    /// 動いたり消えたりしても、それより前の区間の見た目を保つ。**クリップを割る前に**呼ぶ — エディタに出しているクリップを、
    /// 割る前のクリップで引く。
    pub(super) fn split_shots_at(&mut self, cuts: &[f64]) {
        let mut camera = std::mem::take(&mut self.camera);
        for beat in std::iter::once(0.0).chain(cuts.iter().copied()) {
            camera.split_at(self, beat);
        }
        self.camera = camera;
    }

    /// [`CameraTrack::drop_redundant`] を曲に掛け、残った写しに id を振る。**クリップを動かし終えてから**呼ぶ。
    pub(super) fn drop_redundant_shots(&mut self) {
        let mut camera = std::mem::take(&mut self.camera);
        camera.drop_redundant(self);
        for s in camera.shots.iter_mut().filter(|s| s.id == 0) {
            s.id = self.alloc_shot_id();
        }
        self.camera = camera;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::mk_section;

    fn shot(id: u32, start: f64, left: f64, follow: FollowMode, header_w: f32) -> Shot {
        let look = ShotLook { left_beats: left - start, visible_beats: 16.0, follow, header_w, ..ShotLook::default() };
        Shot { id, start_beat: start, name: String::new(), look }
    }

    fn song(shots: Vec<Shot>) -> Song {
        let mut s = Song { camera: CameraTrack { shots }, ..Song::default() };
        s.ids.next_shot_id = 100;
        s
    }

    /// 時刻 `beat` に見えるもの: どのショットの見た目か (header_w で見分ける) と左端。
    fn seen(s: &Song, beat: f64) -> (f32, f64) {
        let shot = s.camera.shot_at(beat).unwrap();
        (shot.look.header_w, shot.left_at(beat, 16.0).max(0.0))
    }

    #[test]
    fn page_shot_keeps_the_playhead_visible_even_before_its_head() {
        for (start, left) in [(33.0, 25.0), (33.0, 100.0), (0.0, 0.0), (40.0, 40.0)] {
            let s = song(vec![shot(1, start, left, FollowMode::Page, 1.0)]);
            for i in 0..1000 {
                let beat = f64::from(i) * 0.1;
                let (_, l) = seen(&s, beat);
                assert!((l..l + 16.0 + 1e-6).contains(&beat), "start={start} left={left} beat={beat} l={l}");
            }
        }
    }

    /// 頭が画面の左端にあるショット: コマの時刻が頭より僅かに手前へずれても、頭のコマは 1 ページ目。
    #[test]
    fn page_shot_first_frame_is_its_first_page() {
        let s = song(vec![shot(1, 0.0, 0.0, FollowMode::Page, 1.0), shot(2, 20.0, 20.0, FollowMode::Page, 2.0)]);
        assert_eq!(seen(&s, 19.999_999_999_999_99), (2.0, 20.0));
        assert_eq!(seen(&s, 35.999_999_999_999_99), (2.0, 36.0));
    }

    /// 時間操作の後も、残った時刻には前と同じ絵が (ずれた分だけ動いて) 見える。追従の 3 方式すべて。
    #[test]
    fn time_ops_keep_what_each_remaining_beat_showed() {
        /// (操作, 動かした後の拍と、そこへ来る元の拍)。
        type Case = (&'static str, fn(&mut Song) -> Option<Ripple>, &'static [(f64, f64)]);
        let cases: [Case; 5] = [
            ("[20, 36) を消す", |s| s.delete_time_range(20.0, 36.0), &[(4.5, 4.5), (15.5, 15.5), (24.5, 40.5), (50.5, 66.5)]),
            ("拍 34 に 8 拍", |s| s.insert_time(34.0, 8.0), &[(20.5, 20.5), (32.5, 32.5), (44.5, 36.5), (70.5, 62.5)]),
            ("[30, 34) を複製", |s| s.duplicate_time_range(30.0, 34.0), &[(29.5, 29.5), (32.5, 32.5), (36.5, 32.5), (68.5, 64.5)]),
            ("帯を拍 8 へ", |s| s.move_section(1, 8.0), &[(4.5, 4.5), (9.5, 21.5), (20.5, 32.5), (26.5, 10.5), (62.5, 62.5)]),
            ("帯を拍 40 へ", |s| s.move_section(1, 40.0), &[(10.5, 10.5), (24.5, 40.5), (45.5, 25.5), (52.5, 32.5), (62.5, 62.5)]),
        ];
        for mode in [FollowMode::Off, FollowMode::Scroll, FollowMode::Page] {
            let mut base =
                song(vec![shot(1, 10.0, 5.0, mode, 1.0), shot(2, 30.0, 27.0, mode, 2.0), shot(3, 60.0, 70.0, mode, 3.0)]);
            base.sections = vec![mk_section(1, 20.0, 16.0)];
            for (what, edit, beats) in cases {
                let mut s = base.clone();
                edit(&mut s).expect(what);
                for &(to, from) in beats {
                    let (was, got) = (base.camera.shot_at(from).unwrap(), seen(&s, to));
                    let left = (was.left_at(from, 16.0) + (to - from)).max(0.0);
                    assert!(
                        got.0 == was.look.header_w && (got.1 - left).abs() < 1e-6,
                        "{mode:?} {what}: 拍 {to} は {got:?} (期待 {:?})",
                        (was.look.header_w, left)
                    );
                }
                let shots = &s.camera.shots;
                assert!(shots.windows(2).all(|w| w[0].start_beat < w[1].start_beat), "{mode:?} {what}: 並び");
                let ids: std::collections::HashSet<u32> = shots.iter().map(|x| x.id).collect();
                assert!(ids.len() == shots.len() && !ids.contains(&0), "{mode:?} {what}: id は重複しない");
            }
        }
    }

    /// ショットの頭と、そのショットが指すものの間で時間が増減しても、前と同じクリップを選び、同じ所を見せる。
    #[test]
    fn time_ops_keep_what_a_shot_points_at_far_from_its_head() {
        type Case = (&'static str, fn(&mut Song) -> Option<Ripple>, f64);
        let cases: [Case; 3] = [
            ("手前の [16, 24) を消す", |s| s.delete_time_range(16.0, 24.0), 24.0),
            ("手前に 4 拍差し込む", |s| s.insert_time(16.0, 4.0), 36.0),
            ("そのクリップの帯を拍 8 へ", |s| s.move_section(1, 8.0), 8.0),
        ];
        // 拍 0 のショットが、クリップ [32, 40) を選んで開き、アレンジもそこを止めて見せている。
        let mut base = song(vec![shot(1, 0.0, 32.0, FollowMode::Off, 1.0)]);
        let key = ClipKey { track_id: 1, clip_id: 1 };
        let clip = crate::model::Clip { id: 1, start_beat: 32.0, length_beats: 8.0, ..Default::default() };
        base.tracks = vec![crate::model::Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Default::default() }];
        base.sections = vec![mk_section(1, 32.0, 8.0)];
        let look = &mut base.camera.shots[0].look;
        look.visible_beats = 8.0;
        look.selection =
            Some(ShotSelection { start_beats: 32.0, end_beats: 40.0, lanes: vec![crate::model::LaneRef::Track(1)] });
        let span = ShotSpan { left_beats: 33.0, visible_beats: 4.0 };
        look.clip_editor = Some(ShotClipEditor::Audio { clip: ShotClip::Clip(key), span });
        for (what, edit, clip_at) in cases {
            let mut s = base.clone();
            edit(&mut s).expect(what);
            assert_eq!(s.clip_by_key(key).unwrap().start_beat, clip_at, "前提: {what}");
            let [shot] = s.camera.shots.as_slice() else { panic!("{what}: 絵が変わらない写しが残った") };
            let selected = shot.look.time_selection(0.0).unwrap();
            assert_eq!((selected.start_beat, selected.end_beat), (clip_at, clip_at + 8.0), "{what}: 選択");
            assert_eq!(shot.look.left_beats, clip_at, "{what}: アレンジの左端");
            assert_eq!(shot.look.clip_editor.as_ref().unwrap().span().left_beats, clip_at + 1.0, "{what}: エディタの左端");
        }
    }

    /// 時間の写しのショットは、写した範囲の外を指していればそのまま同じ所を、中を指していれば写しの方を見せる。
    #[test]
    fn a_copy_shows_the_copied_music_and_leaves_the_rest_where_it_is() {
        // 止めたカメラ 1 つ。頭が画面の外にある区間を複製しても、カメラは止まったまま。
        let mut still = song(vec![shot(1, 0.0, 0.0, FollowMode::Off, 1.0)]);
        still.duplicate_time_range(16.0, 24.0).unwrap();
        assert_eq!(still.camera.shots.iter().map(|x| (x.start_beat, x.stored_left())).collect::<Vec<_>>(), [(0.0, 0.0)]);

        // 拍 16 のショットが、頭に掛かっていないクリップ [20, 24) を選んで開いている。[16, 24) を拍 24 へ複製する。
        let mut s = song(vec![shot(1, 0.0, 0.0, FollowMode::Off, 1.0), shot(2, 16.0, 16.0, FollowMode::Off, 2.0)]);
        let key = ClipKey { track_id: 1, clip_id: 1 };
        let clip = crate::model::Clip { id: 1, start_beat: 20.0, length_beats: 4.0, ..Default::default() };
        s.tracks = vec![crate::model::Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Default::default() }];
        let look = &mut s.camera.shots[1].look;
        look.selection =
            Some(ShotSelection { start_beats: 4.0, end_beats: 8.0, lanes: vec![crate::model::LaneRef::Track(1)] });
        let span = ShotSpan { left_beats: 5.0, visible_beats: 2.0 };
        look.clip_editor = Some(ShotClipEditor::Audio { clip: ShotClip::Clip(key), span });
        s.duplicate_time_range(16.0, 24.0).unwrap();
        for (head, clip_at) in [(16.0, 20.0), (24.0, 28.0)] {
            let shot = s.camera.shot_starting_at(head).unwrap();
            let Some(ShotClipEditor::Audio { clip, span }) = &shot.look.clip_editor else { panic!("拍 {head}") };
            let shown = clip.resolve(&s, head).and_then(|key| s.clip_by_key(key)).unwrap();
            let selected = shot.look.time_selection(head).unwrap();
            assert_eq!(
                (shown.start_beat, head + span.left_beats, selected.start_beat, selected.end_beat),
                (clip_at, clip_at + 1.0, clip_at, clip_at + 4.0),
                "拍 {head} のショット"
            );
        }
    }

    /// 連続のショット 1 つの曲では、どの時間操作をしてもショットが増えない。
    #[test]
    fn time_ops_leave_no_needless_shots() {
        let mut s = song(vec![shot(1, 10.0, 5.0, FollowMode::Scroll, 1.0)]);
        s.delete_time_range(20.0, 24.0).unwrap();
        s.insert_time(12.0, 4.0).unwrap();
        s.duplicate_time_range(16.0, 20.0).unwrap();
        s.sections = vec![mk_section(1, 20.0, 16.0)];
        s.move_section(1, 40.0).unwrap();
        assert_eq!(s.camera.shots.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1]);
    }

    /// 別のプロジェクトへ貼るときは、番号がたまたま一致した別のトラックを指さないようショットを運ばない。
    #[test]
    fn paste_into_another_project_carries_no_shots() {
        let src = song(vec![shot(1, 0.0, 0.0, FollowMode::Off, 1.0)]);
        let copy = src.copy_time_range(4.0, 8.0).unwrap();
        let mut dst = song(Vec::new());
        dst.paste_time_range(0.0, &copy, false).unwrap();
        assert!(dst.camera.is_empty());
        dst.paste_time_range(0.0, &copy, true).unwrap();
        assert_eq!(dst.camera.shots.len(), 1);
    }

    #[test]
    fn wire_carries_no_shots() {
        let cfg = bincode::config::standard();
        let with = song(vec![shot(1, 0.0, 0.0, FollowMode::Off, 1.0)]);
        let mut without = with.clone();
        without.camera = CameraTrack::default();
        let bytes = bincode::encode_to_vec(&with, cfg).unwrap();
        assert_eq!(bytes, bincode::encode_to_vec(&without, cfg).unwrap());
        let (back, _): (Song, usize) = bincode::decode_from_slice(&bytes, cfg).unwrap();
        assert_eq!(back, without);
    }

    #[test]
    fn load_repairs_broken_shots() {
        let mut nan = shot(3, 8.0, 0.0, FollowMode::Off, 1.0);
        nan.look.visible_beats = f64::NAN;
        let mut s = song(vec![shot(2, 4.0, 0.0, FollowMode::Off, 2.0), nan, shot(2, 0.0, 0.0, FollowMode::Off, 1.0)]);
        s.normalize_after_load().unwrap();
        let starts: Vec<f64> = s.camera.shots.iter().map(|x| x.start_beat).collect();
        assert_eq!(starts, vec![0.0, 4.0]);
        assert_ne!(s.camera.shots[0].id, s.camera.shots[1].id);
        let once = s.clone();
        s.normalize_after_load().unwrap();
        assert_eq!(s, once, "冪等");
    }

    /// エディタに出しているクリップ: 分割で id が替わっても頭にあるものを追い、時間操作で割っても同じクリップの同じ所が見える。
    #[test]
    fn clip_editor_keeps_showing_the_same_music() {
        let mut s = song(Vec::new());
        let track_id = 1;
        let clip = |id: u32, start: f64| crate::model::Clip { id, start_beat: start, length_beats: 8.0, ..Default::default() };
        let clips = vec![clip(1, 0.0), clip(2, 8.0)];
        s.tracks = vec![crate::model::Track { id: track_id, clips, next_clip_id: 3, ..Default::default() }];
        let key = |clip_id| ClipKey { track_id, clip_id };
        let mut one = shot(1, 2.0, 0.0, FollowMode::Off, 1.0);
        let head = ShotClip::new(&s, key(1), 2.0);
        assert_eq!(head, ShotClip::AtHead(track_id));
        assert_eq!(ShotClip::new(&s, key(2), 2.0), ShotClip::Clip(key(2)));
        one.look.clip_editor =
            Some(ShotClipEditor::Audio { clip: head, span: ShotSpan { left_beats: -1.0, visible_beats: 4.0 } });
        let lanes = vec![crate::model::LaneRef::Track(track_id)];
        one.look.selection = Some(crate::model::ShotSelection { start_beats: -2.0, end_beats: 6.0, lanes });
        s.camera.shots.push(one);
        // 10 拍で割っても、後ろの片は 2 拍の頭のクリップ (1) の 1 拍目からを見せる。
        s.split_shots_at(&[10.0]);
        let back = s.camera.shots.last().unwrap();
        let Some(ShotClipEditor::Audio { clip, span }) = &back.look.clip_editor else { panic!() };
        assert_eq!(clip.resolve(&s, back.start_beat), Some(key(1)));
        assert_eq!(back.start_beat + span.left_beats, 1.0);
        let sel = back.look.time_selection(back.start_beat).unwrap();
        assert_eq!((sel.start_beat, sel.end_beat), (0.0, 8.0));
        s.drop_redundant_shots();
        assert_eq!(s.camera.shots.len(), 1, "絵が変わらない写しは残さない");
    }

    #[test]
    fn editor_follow_depends_only_on_time() {
        let w = (8.0, 24.0);
        let left = |mode, pos| editor_left(mode, pos, 10.0, 4.0, w);
        assert_eq!(left(FollowMode::Page, Some(4.0)), 10.0, "クリップの前");
        assert_eq!(left(FollowMode::Page, Some(11.0)), 10.0);
        assert_eq!(left(FollowMode::Page, Some(15.0)), 14.0);
        assert_eq!(left(FollowMode::Page, Some(24.0)), 22.0);
        assert_eq!(left(FollowMode::Page, Some(90.0)), 22.0, "過ぎたら最後のページ");
        assert_eq!(left(FollowMode::Scroll, Some(9.0)), 8.0);
        assert_eq!(left(FollowMode::Scroll, Some(16.0)), 14.0);
        assert_eq!(left(FollowMode::Off, Some(16.0)), 10.0);
        assert_eq!(left(FollowMode::Page, None), 10.0, "鳴っていないセル");
        assert_eq!(editor_left(FollowMode::Page, Some(20.0), 8.0, 16.0, w), 8.0, "全体が見えている");
    }
}
