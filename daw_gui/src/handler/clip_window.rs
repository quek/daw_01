//! handler::clip_window — **クリップへの編集が効く範囲** = そのクリップの窓に見えている片 (r.md #132 残件、
//! 2026-09-15 決定)。
//!
//! Inspector の値 (gain / pan / 移調 / フォルマント / 逆再生 / 伸縮 mode / fade / 画像の属性)、
//! Auto-Fade、Auto-Warp / onset 検出が、ここを通って event を選ぶ。 窓の中でひと続きの
//! 片は 1 つの event として編集し、表示もひと続きから読む (規則の正本は `common::model::window_edit`)。
//! 字幕は 1 クリップに 1 つで、中に event を持たないので通らない。
//! content を共有する反対側のクリップ (分割の片) には効かない。 content を共有して **同じ窓** を見る
//! linked clip には、同じ片なので一緒に効く (`docs/plan_clip_content_window.md`)。

use crate::app_types::*;
use crate::state::*;
use common::model::{ClipContent, ContentId, EventFade, TimedEvent, edit_runs, fade_targets, run_around, run_fade, shown_indices, sorted_by_start};

/// content から時間軸を持つ event 列を引く口 (`ClipContent::audio_events` 等)。
pub(crate) type EventsOf<E> = fn(&ClipContent) -> Option<&[E]>;
/// [`EventsOf`] の可変版 (`ClipContent::audio_events_mut` 等)。
pub(crate) type EventsMut<E> = fn(&mut ClipContent) -> Option<&mut Vec<E>>;

impl AppData {
    /// クリップ `target` の content と、編集が効く event の index (開始拍順)。 窓に見えている片が無ければ
    /// 空。 audio は Audio Editor がこのクリップを開いて event を選んでいれば、その選択が優先する
    /// ([`Self::audio_edit_targets`])。
    pub(crate) fn clip_shown_targets<E: TimedEvent>(
        &self,
        target: ClipKey,
        events_of: EventsOf<E>,
    ) -> Option<(ContentId, Vec<usize>)> {
        self.clip_shown_targets_of(self.cur.song_doc.song().clip_by_key(target)?, events_of)
    }

    /// [`Self::clip_shown_targets`] の、クリップ本体を手に持っている版 (key から引き直さない)。
    pub(crate) fn clip_shown_targets_of<E: TimedEvent>(
        &self,
        clip: &common::model::Clip,
        events_of: EventsOf<E>,
    ) -> Option<(ContentId, Vec<usize>)> {
        let events = events_of(self.cur.song_doc.song().clip_contents.get(&clip.content_id)?)?;
        Some((clip.content_id, shown_indices(events, clip.content_window())))
    }

    /// audio 版 [`Self::clip_shown_targets`]: Audio Editor が `target` を開いて event を選んでいれば選んだ
    /// event (範囲外の index は捨てる)、そうでなければ窓に見えている片。 どちらも開始拍順。
    pub(crate) fn audio_edit_targets(&self, target: ClipKey) -> Option<(ContentId, Vec<usize>)> {
        self.audio_edit_targets_of(target, self.cur.song_doc.song().clip_by_key(target)?)
    }

    /// [`Self::audio_edit_targets`] の、クリップ本体を手に持っている版。
    pub(crate) fn audio_edit_targets_of(
        &self,
        target: ClipKey,
        clip: &common::model::Clip,
    ) -> Option<(ContentId, Vec<usize>)> {
        let (content_id, shown) = self.clip_shown_targets_of(clip, ClipContent::audio_events)?;
        if self.cur.peph.audio_editor_clip != Some(target) {
            return Some((content_id, shown));
        }
        let events = self.cur.song_doc.song().clip_contents.get(&content_id)?.audio_events()?;
        let selected = sorted_by_start(events, &self.selected_audio_event_indices());
        Some((content_id, if selected.is_empty() { shown } else { selected }))
    }

    /// Audio Editor で選んでいた event を窓の端で切った後、選択を見えている片だけにする (隠れた片しか選んでいなければ、そのまま)。
    pub(crate) fn narrow_audio_event_selection(&mut self) {
        let selected = self.selected_audio_event_indices();
        let clip = self.cur.peph.audio_editor_clip.and_then(|key| self.cur.song_doc.song().clip_by_key(key));
        let Some(clip) = clip.filter(|_| !selected.is_empty()) else {
            return;
        };
        let Some(events) = self.cur.song_doc.song().clip_contents.get(&clip.content_id).and_then(ClipContent::audio_events) else {
            return;
        };
        let shown = fade_targets(events, &selected, clip.content_window());
        if shown.len() < selected.len() {
            self.set_audio_event_selection(&shown);
        }
    }

    /// `targets` (content `content_id` の event の index) を、窓の中でひと続きの片ごとに `f` で編集する
    /// (1 回の `edit_song`)。 値が変わらなければ履歴にも dirty にも残さない。
    pub(crate) fn edit_event_runs<E: TimedEvent>(
        &mut self,
        (content_id, targets): (ContentId, Vec<usize>),
        events_mut: EventsMut<E>,
        f: impl FnMut(&mut E),
    ) {
        if targets.is_empty() {
            return;
        }
        self.edit_song_checked(|song| {
            let Some(events) = song.clip_contents.get_mut(&content_id).and_then(events_mut) else {
                return false;
            };
            let before: Vec<E> = targets.iter().filter_map(|&i| events.get(i).cloned()).collect();
            edit_runs(events, &targets, f);
            targets.iter().filter_map(|&i| events.get(i)).ne(before.iter())
        });
    }

    /// 表示用: クリップ `clip` の編集が効く片 `targets` の **最初のひと続き** の先頭の event と、そのひと続きの fade
    /// (位置・長さ・両端。 窓に見えている分だけ)。 `anchor` (Audio Editor の選択の代表) があれば、それを含むひと続き。
    pub(crate) fn clip_edit_anchor<E: TimedEvent>(
        &self,
        clip: &common::model::Clip,
        targets: &[usize],
        events_of: EventsOf<E>,
        anchor: Option<usize>,
    ) -> Option<(&E, EventFade)> {
        let events = events_of(self.cur.song_doc.song().clip_contents.get(&clip.content_id)?)?;
        let at = |list: &[usize]| anchor.and_then(|a| list.iter().position(|&i| i == a)).unwrap_or(0);
        let window = clip.content_window();
        let faded = fade_targets(events, targets, window);
        let fade = run_fade(events, run_around(events, &faded, at(&faded)))?.within(window);
        Some((events.get(*targets.get(at(targets))?)?, fade))
    }
}
