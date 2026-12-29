//! handler::pianoroll_open — ピアノロールに**開いているクリップ** (`docs/plan_note_ownership.md` §4)。
//!
//! 普段は選択から求める。ノートの面 (選ぶ・動かす・描く・空白のクリック) が範囲を書くと、範囲はそのノートの所だけに
//! なるので、そのとき出ていたクリップを [`PianorollOpened`] に覚えて出し続ける。アレンジ・セルの面で選び直すと空に戻る。
use crate::state::project::PendingFit;
use crate::app_types::EditSurface;
use crate::state::*;
use common::model::{ClipKey, LaneRef, PianoRollViewState, Song, TimeSelection};

/// ノートの選択か (鍵盤行を含む範囲)。
pub(crate) fn is_note_range(sel: &TimeSelection) -> bool {
    sel.lanes.iter().any(|l| matches!(l, LaneRef::KeyTrack { .. }))
}

/// 鍵盤行が指すクリップ (出てくる順)。
pub(crate) fn key_track_clips(sel: &TimeSelection) -> Vec<ClipKey> {
    let mut out: Vec<ClipKey> = Vec::new();
    // 鍵盤行はクリップごとに続けて並ぶ (1 クリップで最大 128 行) ので、直前と同じクリップは調べ直さない。
    let mut last = None;
    for lane in &sel.lanes {
        if let LaneRef::KeyTrack { clip, .. } = *lane
            && last.replace(clip) != Some(clip)
            && !out.contains(&clip)
        {
            out.push(clip);
        }
    }
    out
}

/// アレンジのクリップ群を選ぶ範囲 = 外接区間 × それらのトラック。セルは曲の時間軸に居ないので入らない。
pub(crate) fn clip_range(song: &Song, clips: &[ClipKey]) -> Option<TimeSelection> {
    let (mut start, mut end) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut lanes: Vec<LaneRef> = Vec::new();
    for key in clips.iter().filter(|key| !song.is_session_clip(**key)) {
        let Some(clip) = song.clip_by_key(*key) else { continue };
        let (s, e) = clip.song_window();
        (start, end) = (start.min(s), end.max(e));
        let lane = LaneRef::Track(key.track_id);
        if !lanes.contains(&lane) {
            lanes.push(lane);
        }
    }
    if lanes.is_empty() { None } else { TimeSelection::new(start, end, lanes) }
}

/// 大きさ `(幅, 高さ)` (px) のグリッドに表示を合わせられるか (測る前は 0)。
pub(super) fn can_fit_pianoroll((w, h): (f32, f32)) -> bool {
    w >= 16.0 && h >= 16.0
}

impl AppData {
    /// `shown` を開いたときに出る、グリッドの高さを変えるもの: 歌詞の帯と、上の帯を折り返させうる「鳴る音で確定」。
    pub(crate) fn pianoroll_bands(&self, shown: &[ClipKey]) -> (bool, bool) {
        (self.lyric_strip_track(shown).is_some(), self.can_freeze_shown_pitch())
    }

    /// 帯が出入りすると、グリッドの高さが変わる。測り直してからもう 1 度合わせるよう予約する。
    pub(super) fn refit_when_bands_move(&mut self, shown: &[ClipKey], to_range: bool) {
        if self.cur.peph.pianoroll_measured_bands != self.pianoroll_bands(shown) {
            self.cur.peph.pending_pianoroll_fit = Some(PendingFit { shown: shown.to_vec(), to_range });
        }
    }

    /// 予約を、大きさ `grid` のグリッドに `shown` を出しているこのフレームで片付けるか (合わせるか、開くクリップが替わったので捨てる)。
    /// 小さすぎて合わせられない間は、持ったまま待つ (片付けようとすると予約し直しになり、毎フレーム描き続ける)。
    pub(crate) fn pianoroll_fit_is_due(&self, grid: (f32, f32), shown: &[ClipKey]) -> bool {
        let pending = self.cur.peph.pending_pianoroll_fit.as_ref();
        pending.is_some_and(|fit| can_fit_pianoroll(grid) || fit.shown != shown)
    }

    /// 予約してあった表示合わせを、グリッドの大きさを測った後に行う。
    pub(crate) fn run_pending_piano_roll_fit(&mut self) {
        let Some(fit) = self.cur.peph.pending_pianoroll_fit.take().filter(|fit| fit.shown == self.shown_pianoroll_clips()) else { return };
        if fit.to_range { self.fit_piano_roll_to_range() } else { self.fit_piano_roll_to_clip() }
    }

    /// ピアノロールに同時表示する MIDI クリップ群。**何を出すかの答えはこの 1 つ** — 開いているクリップ
    /// ([`PianorollOpened`]) が残っていれば開いた順に、無ければ選択から ([`Self::clips_to_open`])。
    #[must_use]
    pub fn shown_pianoroll_clips(&self) -> Vec<ClipKey> {
        // 消えたクリップは覚えたまま、ここで除く (取り消しで戻れば、また出る)。
        let opened = self.cur.selection.opened.clips.iter().copied();
        let opened: Vec<ClipKey> = opened.filter(|key| self.is_midi_clip(*key)).collect();
        if opened.is_empty() { self.clips_to_open() } else { opened }
    }

    /// 選択が開く MIDI クリップ (開始拍順)。ランチャーのセルを選んでいるときは**そのセル** (セルは時間軸に居ないので
    /// 範囲では表せない、`docs/plan_range_selection.md` §2.2)。範囲が部分的にしか掛かっていないクリップも入る —
    /// 範囲でノートを編集する用途 (Live §10.8.3 の multi-clip editing) がそこで成立する。
    fn clips_to_open(&self) -> Vec<ClipKey> {
        // 開いているクリップが全部消えた後の相手 ([`Self::selected_clips`]) は、ここを引き返さない。
        if self.cur.selection.time.is_none() && !self.has_live_launcher_cells() {
            return Vec::new();
        }
        let mut out = self.selected_clip_refs();
        out.retain(|key| self.is_midi_clip(*key));
        out
    }

    /// 現在の対象 (target) クリップ = 新規ノートの所属先・凡例で強調される行。
    /// focus ヒント (`ui_ephemeral.pianoroll_focus_clip`) が表示集合に含まれていれば
    /// それを、含まれなければ先頭の表示クリップを返す。
    /// 表示 MIDI クリップが無いときは `None`。
    #[must_use]
    pub fn pianoroll_target_clip(&self) -> Option<ClipKey> {
        self.pianoroll_target_in(&self.shown_pianoroll_clips())
    }

    /// [`Self::pianoroll_target_clip`] の、表示集合 (`shown_pianoroll_clips`) を引いてある版。
    pub(crate) fn pianoroll_target_in(&self, shown: &[ClipKey]) -> Option<ClipKey> {
        if let Some(focus) = self.cur.peph.pianoroll_focus_clip
            && shown.contains(&focus)
        {
            return Some(focus);
        }
        shown.first().copied()
    }

    /// アレンジ / セルの面から範囲を書く。ピアノロールに開いているクリップは、選択から求め直す。
    pub(super) fn write_clip_range(&mut self, next: Option<TimeSelection>) {
        self.cur.selection.time = next;
        self.cur.selection.hidden_note = None;
        self.cur.selection.opened = PianorollOpened::default();
    }

    /// 範囲で**クリップを**選んでいるか (ノートの選択ではなく)。
    pub(crate) fn has_clip_range(&self) -> bool {
        self.cur.selection.time.as_ref().is_some_and(|sel| !is_note_range(sel))
    }

    /// ノートの面から範囲を差し替える。出ているクリップは開いたまま、範囲のノートのクリップを足す。
    ///
    /// `None` = ノートの選択だけを外す (空白のクリック)。面はノートのままなので、続けて押した Delete や D には相手が無い
    /// (クリップの範囲へ戻すと、クリップが消えたり増えたりする)。
    pub(crate) fn set_note_range(&mut self, next: Option<TimeSelection>) {
        self.keep_opened_clips();
        self.cur.selection.time = next;
        self.cur.selection.hidden_note = None;
        self.follow_time_selection();
        self.cur.selection.last_edit_select = Some(EditSurface::Notes);
        self.open_selected_note_clips();
    }

    /// いま出ているクリップを、選択が替わっても開いたままにする。
    fn keep_opened_clips(&mut self) {
        let shown = self.shown_pianoroll_clips();
        let opened = &mut self.cur.selection.opened;
        if !shown.iter().any(|key| opened.clips.contains(key)) {
            *opened = PianorollOpened { clips: shown.clone(), viewed: shown };
        }
    }

    /// クリップ `clip` を、出ているクリップに足して開く (選択と、描く先のクリップは変えない)。
    pub(super) fn open_in_piano_roll(&mut self, clip: ClipKey) {
        let shown = self.shown_pianoroll_clips();
        if shown.contains(&clip) {
            return;
        }
        let target = self.pianoroll_target_in(&shown);
        self.keep_opened_clips();
        self.cur.selection.opened.clips.push(clip);
        self.cur.peph.pianoroll_focus_clip = target;
    }

    /// 選んでいるノートのクリップを、開いているクリップの末尾へ足す。
    pub(super) fn open_selected_note_clips(&mut self) {
        let clips = self.cur.selection.time.as_ref().map(key_track_clips).unwrap_or_default();
        let opened = &mut self.cur.selection.opened.clips;
        for clip in clips {
            if !opened.contains(&clip) {
                opened.push(clip);
            }
        }
    }

    /// 開いているクリップが増減したら (加わる・消える・取り消しで戻る)、それまでの位置と倍率を写す。横の位置の原点は
    /// 1 つだけのときと複数のときで違う ([`Self::pianoroll_origin_in`]) ので、写さないと画面が横へ飛ぶ。
    /// アレンジで選び直したときは何もしない (そのクリップの位置を見せる)。
    pub(crate) fn carry_piano_roll_view(&mut self) {
        if self.cur.selection.opened.clips.is_empty() {
            return;
        }
        let shown = self.shown_pianoroll_clips();
        if shown.is_empty() || shown == self.cur.selection.opened.viewed {
            return;
        }
        let was = std::mem::replace(&mut self.cur.selection.opened.viewed, shown.clone());
        if was.is_empty() || was.len() == 1 && self.live_clip_key(was[0]).is_none() {
            return;
        }
        let view = self.piano_roll_view_state_in(&was);
        #[allow(clippy::cast_possible_truncation)]
        let shift = (self.pianoroll_origin_in(&was) - self.pianoroll_origin_in(&shown)) as f32;
        if let Some(stored) = self.stored_piano_roll_view(&shown) {
            *stored = PianoRollViewState { scroll_beat: view.scroll_beat + shift, ..view };
        }
        if shown.len() >= 2 {
            // 自動の全体表示を起こさない。
            self.cur.view.look.multi_clip_view_key = shown;
        }
    }
}
