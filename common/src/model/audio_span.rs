//! オーディオエディタの **範囲** (中身の拍の区間) の編集: 端で切り、入っている片だけを消す・動かす・写す
//! (`docs/plan_range_selection.md` §8.1)。
//!
//! 置いた先は上書きする (アレンジの [`Track::place_clip`](super::Track::place_clip) と同じ)。重ねて鳴らすのは、片の端を隣へ
//! 伸ばしたときだけ。

use super::{AudioContent, AudioEvent, ClipContent, ClipKey, ContentId, RawHead, Song, TimedEvent, at_or_after, event_piece, spans_overlap};

/// 中身の拍の区間 `(頭, 終わり)`。
type Span = (f64, f64);

impl Song {
    /// クリップ `key` の中身の、区間 `span` に掛かる audio event の番号。
    #[must_use]
    pub fn audio_in_span(&self, key: ClipKey, span: Span) -> Vec<usize> {
        let events = self.audio_of(key).map_or(&[][..], |(_, a)| a.events.as_slice());
        (0..events.len()).filter(|&i| spans_overlap((events[i].start(), events[i].end()), span)).collect()
    }

    /// 区間 `span` の端をまたぐ audio event があるか (= 範囲だけを編集するには、先に切る)。
    #[must_use]
    pub fn audio_span_crosses(&self, key: ClipKey, span: Span) -> bool {
        let content = self.clip_by_key(key).and_then(|c| self.clip_contents.get(&c.content_id));
        content.is_some_and(|c| matches!(c, ClipContent::Audio(_)) && (Self::content_crosses(c, span.0) || Self::content_crosses(c, span.1)))
    }

    /// 区間 `span` の端をまたぐ audio event を、端で切る (切れ目を入れるだけで、音は変わらない)。切ったら `true`。
    pub fn cut_audio_span(&mut self, key: ClipKey, span: Span) -> bool {
        let crosses = self.audio_span_crosses(key, span);
        if crosses {
            let mut cuts = vec![(key, vec![span.0, span.1])];
            // 同じ中身を見るクリップ全部に、新しい片が読む素材の位置を書かせる (続けて片を動かす・消すと、後からは分からない)。
            cuts.extend(self.viewers_of_audio(key).into_iter().filter(|&k| k != key).map(|k| (k, Vec::new())));
            self.cut_clip_contents(&cuts);
        }
        crosses
    }

    /// 区間 `span` の音だけを消す。時間は詰めない。消したら `true`。
    pub fn delete_audio_span(&mut self, key: ClipKey, span: Span) -> bool {
        if self.audio_in_span(key, span).is_empty() {
            return false;
        }
        self.clear_audio_span(key, span, &[]);
        true
    }

    /// 区間 `span` の音を動かせる拍の差 `(左 (0 以下), 右 (0 以上))`。左はクリップの頭まで、右は直後のクリップの頭まで: その先は
    /// このクリップからは見えず、同じ中身を見る隣のクリップ (分割の片) が鳴らす所。
    #[must_use]
    pub fn audio_span_room(&self, key: ClipKey, span: Span) -> Span {
        let Some((clip, (_, audio))) = self.clip_by_key(key).zip(self.audio_of(key)) else { return (0.0, 0.0) };
        let moving = self.audio_in_span(key, span).into_iter().map(|i| &audio.events[i]);
        let (lo, hi) = moving.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), e| (lo.min(e.start().max(span.0)), hi.max(e.end().min(span.1))));
        if lo > hi {
            return (0.0, 0.0);
        }
        ((clip.content_window().0 - lo).min(0.0), (self.audio_end_limit(key) - hi).max(0.0))
    }

    /// クリップ `key` の中で音を置ける所の終わり (中身の拍。直後のクリップの頭、居なければ無限大)。
    fn audio_end_limit(&self, key: ClipKey) -> f64 {
        let clip = self.clip_by_key(key).filter(|_| !self.is_session_clip(key));
        let next = clip.zip(self.track_by_id(key.track_id)).map(|(clip, track)| clip.song_to_content_beat(track.next_clip_head(clip.start_beat)));
        next.unwrap_or(f64::INFINITY)
    }

    /// 区間 `span` の音を `delta` 拍動かす ([`Self::audio_span_room`] まで)。返り値は動いた拍 (動かせる音が無ければ `None`)。
    pub fn move_audio_span(&mut self, key: ClipKey, span: Span, delta: f64) -> Option<f64> {
        let room = self.audio_span_room(key, span);
        let delta = delta.clamp(room.0, room.1);
        if self.audio_in_span(key, span).is_empty() {
            return None;
        }
        self.cut_audio_span(key, span);
        let indices = self.audio_in_span(key, span);
        let (content, audio) = self.audio_of(key)?;
        let moving: Vec<(u32, Span)> = indices.iter().map(|&i| &audio.events[i]).map(|e| (e.id, (e.start() + delta, e.end() + delta))).collect();
        let ids: Vec<u32> = moving.iter().map(|m| m.0).collect();
        // 下を空けてから動かす (動かした後だと、切れた残りが読む素材の続きを辿れない)。
        self.make_room(key, moving.iter().map(|m| m.1), &ids);
        let (_, audio) = self.audio_of_mut(key)?;
        for e in audio.events.iter_mut().filter(|e| ids.contains(&e.id)) {
            e.event_start_in_clip_beats += delta;
        }
        audio.events.sort_by(|a, b| a.start().total_cmp(&b.start()));
        for id in ids {
            self.shift_raw_heads(content, id, delta);
        }
        Some(delta)
    }

    /// 区間 `span` の音の写しを、`by` 拍ずらして置く。写す音か、置く所が無ければ `false`。
    pub fn copy_audio_span(&mut self, key: ClipKey, span: Span, by: f64) -> bool {
        if self.audio_in_span(key, span).is_empty() || at_or_after(span.0 + by, self.audio_end_limit(key)) {
            return false;
        }
        self.cut_audio_span(key, span);
        let from = self.audio_in_span(key, span);
        let mut heads = self.carried_event_heads(key, &from);
        heads.iter_mut().for_each(|h| h.beat += by);
        let project_id = self.project_id;
        let Some((content, audio)) = self.audio_of(key) else { return false };
        let copy = |&i: &usize| {
            let mut copy = audio.events[i].clone();
            // 写した take は、元の take の Melodyne の編集から始める。
            copy.record_copied_from(project_id, content);
            copy.event_start_in_clip_beats += by;
            copy
        };
        let copies = from.iter().map(copy).collect();
        self.land_audio(key, copies, &heads)
    }

    /// 写し `events` (もう置く所の拍に居る。`heads` = その錨) を、下の音を上書きして置く。直後のクリップの頭から先は落とす。
    /// 1 つも置けなければ `false`。
    pub fn land_audio(&mut self, key: ClipKey, events: Vec<AudioEvent>, heads: &[RawHead]) -> bool {
        let limit = self.audio_end_limit(key);
        let fits = |e: AudioEvent| match (at_or_after(e.start(), limit), at_or_after(limit, e.end())) {
            (true, _) => None,
            (_, true) => Some(e),
            _ => Some(event_piece(&e, e.start(), limit)),
        };
        let events: Vec<AudioEvent> = events.into_iter().filter_map(fits).collect();
        self.make_room(key, events.iter().map(|e| (e.start(), e.end())), &[]);
        let Some((content, audio)) = self.audio_of_mut(key).filter(|_| !events.is_empty()) else { return false };
        let sources: Vec<(u32, f64)> = events.iter().map(|e| (e.id, e.start())).collect();
        let placed = audio.adopt_events(events);
        self.place_event_heads(content, heads, &sources.into_iter().zip(placed).collect::<Vec<_>>());
        if let Some((_, audio)) = self.audio_of_mut(key) {
            audio.events.sort_by(|a, b| a.start().total_cmp(&b.start()));
        }
        true
    }

    /// `spans` に音を置けるように、窓を伸ばして、下の音を `keep` (id) を除いて消す。
    ///
    /// 消すのは窓に見えている所だけ。窓の外は、同じ中身を見る別のクリップ (分割の片) が鳴らしているかもしれない。
    fn make_room(&mut self, key: ClipKey, spans: impl Iterator<Item = Span> + Clone, keep: &[u32]) {
        let Some(end) = spans.clone().map(|s| s.1).reduce(f64::max) else { return };
        self.extend_clip_to(key, end);
        let Some((lo, hi)) = self.clip_by_key(key).map(super::Clip::content_window) else { return };
        for (a, b) in spans.map(|(a, b)| (a.max(lo), b.min(hi))).filter(|(a, b)| a < b) {
            self.clear_audio_span(key, (a, b), keep);
        }
    }

    /// 区間 `span` の音を、`keep` (id) を除いて消す (またぐものは端で切って、外側を残す)。
    fn clear_audio_span(&mut self, key: ClipKey, span: Span, keep: &[u32]) {
        let Some((_, audio)) = self.audio_of_mut(key) else { return };
        let cuts = |e: &AudioEvent| if keep.contains(&e.id) { Vec::new() } else { vec![span.0, span.1] };
        if !audio.split_events(cuts, 0.0).is_empty() {
            let viewers = self.viewers_of_audio(key);
            self.head_cut_pieces(&viewers);
        }
        if let Some((_, audio)) = self.audio_of_mut(key) {
            audio.events.retain(|e| keep.contains(&e.id) || !spans_overlap((e.start(), e.end()), span));
        }
    }

    /// クリップ `key` と同じ中身を見るクリップ (自分も、セルも)。
    fn viewers_of_audio(&self, key: ClipKey) -> Vec<ClipKey> {
        let Some(content) = self.clip_by_key(key).map(|c| c.content_id) else { return Vec::new() };
        let of = |t: &super::Track| {
            let track_id = t.id;
            t.all_clips().filter(|c| c.content_id == content).map(|c| ClipKey { track_id, clip_id: c.id }).collect::<Vec<_>>()
        };
        self.tracks.iter().flat_map(of).collect()
    }

    fn audio_of(&self, key: ClipKey) -> Option<(ContentId, &AudioContent)> {
        let id = self.clip_by_key(key)?.content_id;
        match self.clip_contents.get(&id)? {
            ClipContent::Audio(audio) => Some((id, audio)),
            _ => None,
        }
    }

    fn audio_of_mut(&mut self, key: ClipKey) -> Option<(ContentId, &mut AudioContent)> {
        let id = self.clip_by_key(key)?.content_id;
        match self.clip_contents.get_mut(&id)? {
            ClipContent::Audio(audio) => Some((id, audio)),
            _ => None,
        }
    }
}
