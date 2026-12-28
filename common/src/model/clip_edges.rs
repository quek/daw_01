//! **クリップの窓の端を動かす編集**。
//!
//! クリップは content への窓なので (`docs/plan_clip_content_window.md`)、端を動かしても中身は曲の上の同じ位置に留まる。
//! アレンジの端の drag・セルの長さとループ・録音での延長は [`Song::trim_clip`] (Shift なら中身ごと伸縮する
//! [`Song::stretch_clip`]) を通り、後始末までが 1 つの編集になる:
//!
//! - アレンジで伸ばした先に居た隣のクリップを、上書き規則で削る ([`Song::carve_clip_range`])。
//! - 端まで見えていた中身を、新しい端に合わせる ([`ClipContent::follow_window`])。
//! - fade は端と一緒に動く ([`EventFade::with_edges_moved`])。
//! - **リンクしたほかのクリップの見え方は変えない**。 中身を合わせると変わってしまうときは、先に自分だけの中身にする。
//!
//! オーディオエディタとオートメーションの編集が窓からはみ出したときは [`Song::extend_clip_to`]、ピアノロールは
//! [`Song::land_notes`]。

use super::{
    AudioEvent, BEAT_EPS, Clip, ClipContent, ClipFade, ClipKey, ContentId, EventFade, FadeEdge, Song, TimedEvent, at_or_after,
    cuts_span, event_piece, moved_by, spans_overlap,
};

/// 区間 `(頭, 末尾)` (content-local 拍)。
type Span = (f64, f64);

impl Song {
    /// クリップ `key` の窓 (`start_beat` / `length_beats` / `content_offset_beats`) を `edit` で書き換え、後始末をする
    /// (module doc)。 窓が変わらなければ `false`。
    pub fn trim_clip(&mut self, key: ClipKey, edit: impl Fn(&mut Clip)) -> bool {
        self.trim_clips(&[key], edit)
    }

    /// [`Self::trim_clip`] を複数のクリップへ。 同じ中身を同じ窓で見ていたクリップが同じ窓へ動くなら**一緒に**後始末し、
    /// リンクを保つ (1 つずつだと、まだ動いていない仲間の見え方を守るために切り離してしまう)。
    pub fn trim_clips(&mut self, keys: &[ClipKey], edit: impl Fn(&mut Clip)) -> bool {
        let mut moved: Vec<((ContentId, Span, Span), Vec<ClipKey>)> = Vec::new();
        for &key in keys {
            let Some((prev, next)) = self.move_clip_window(key, &edit) else {
                continue;
            };
            let Some(clip) = self.clip_by_key_mut(key) else {
                continue;
            };
            // 字幕の fade はクリップの窓の端に付く (ほかの content では無し = 動かすものが無い)。
            let before = EventFade { start_in_clip_beats: prev.0, len_beats: prev.1 - prev.0, ..clip.window_fade() };
            clip.fade = ClipFade::of(&before.with_edges_moved(moved_by(prev.0, next.0), moved_by(next.1, prev.1)));
            let view = (clip.content_id, prev, next);
            match moved.iter_mut().find(|(v, _)| *v == view) {
                Some((_, linked)) => linked.push(key),
                None => moved.push((view, vec![key])),
            }
        }
        for ((content_id, prev, next), linked) in &moved {
            self.follow_moved_window(*content_id, *prev, *next, linked);
        }
        !moved.is_empty()
    }

    /// クリップ `linked` (同じ中身 `content_id` を見ている) の窓が `prev` から `next` へ動いた後、中身を合わせる。 合わせると
    /// ほかのクリップの見え方が変わるなら、先に `linked` だけの中身にする。
    fn follow_moved_window(&mut self, content_id: ContentId, prev: Span, next: Span, linked: &[ClipKey]) {
        let others: Vec<Span> = self
            .tracks
            .iter()
            .flat_map(|t| t.all_clips().map(|c| (ClipKey { track_id: t.id, clip_id: c.id }, c)))
            .filter(|(k, c)| c.content_id == content_id && !linked.contains(k))
            .map(|(_, c)| c.content_window())
            .collect();
        let changes_others = self.clip_contents.get(&content_id).is_some_and(|content| {
            content.touched_by_window(prev, next).iter().any(|t| others.iter().any(|w| spans_overlap(*t, *w)))
        });
        let alone = others.is_empty() || (changes_others && self.unshare_clips(linked));
        let content_id = linked.first().and_then(|&key| self.clip_by_key(key)).map(|c| c.content_id);
        if let Some(content) = content_id.and_then(|id| self.clip_contents.get_mut(&id)) {
            content.follow_window(prev, next, alone);
        }
    }

    /// time-stretch: クリップ `key` の窓を `edit` で新しい長さにし、中身をその長さへ伸縮する。 伸縮の概念を持たない中身
    /// (字幕) では [`Self::trim_clip`] と同じ。
    ///
    /// 伸縮は **content の拍の軸と窓の起点を同じ倍率にする** ことで行う ([`ClipContent::apply_time_stretch`])。
    /// 固定端 (右端の drag なら左端) は動かない。 共有している中身は先に独立させる — 同じ中身を別の長さで見る
    /// クリップを巻き込まない。
    pub fn stretch_clip(&mut self, key: ClipKey, edit: impl Fn(&mut Clip)) -> bool {
        let stretches = self.clip_by_key(key).is_some_and(|c| {
            c.length_beats > BEAT_EPS && self.clip_contents.get(&c.content_id).is_some_and(ClipContent::stretches)
        });
        if !stretches {
            return self.trim_clip(key, edit);
        }
        let Some((prev, _)) = self.move_clip_window(key, edit) else {
            return false;
        };
        self.unshare_clip(key);
        let Some(clip) = self.clip_by_key_mut(key) else {
            return false;
        };
        let factor = clip.length_beats / (prev.1 - prev.0);
        clip.content_offset_beats = prev.0 * factor;
        let content_id = clip.content_id;
        if let Some(content) = self.clip_contents.get_mut(&content_id) {
            content.apply_time_stretch(factor);
        }
        true
    }

    /// エディタの中の編集で中身が窓の外へ出たとき、クリップ `key` の窓の末尾を content-local 拍 `end` まで伸ばす
    /// (縮めない)。 アレンジでは直後のクリップの頭で止める — エディタに見えていない隣のクリップは削らない。
    pub fn extend_clip_to(&mut self, key: ClipKey, end: f64) {
        let is_cell = self.is_session_clip(key);
        let Some(track) = self.track_by_id_mut(key.track_id) else {
            return;
        };
        let Some(clip) = track.clip_by_id(key.clip_id) else {
            return;
        };
        let (start, old_end) = clip.song_window();
        let mut new_end = clip.content_to_song_beat(end);
        if !is_cell {
            let heads = track.clips.iter().filter(|c| c.id != key.clip_id).map(|c| c.start_beat);
            new_end = heads.filter(|&head| at_or_after(head, old_end)).fold(new_end, f64::min);
        }
        if !at_or_after(old_end, new_end)
            && let Some(clip) = track.clip_by_id_mut(key.clip_id)
        {
            clip.length_beats = new_end - start;
        }
    }

    /// `edit` で窓を書き換え、アレンジで伸びた先に居た隣のクリップを削る。 返り値は content-local の窓の `(前, 後)`
    /// (変わらなければ `None`)。
    fn move_clip_window(&mut self, key: ClipKey, edit: impl FnOnce(&mut Clip)) -> Option<(Span, Span)> {
        let clip = self.clip_by_key_mut(key)?;
        let before = (clip.song_window(), clip.content_window());
        edit(clip);
        let after = (clip.song_window(), clip.content_window());
        if before == after {
            return None;
        }
        // ランチャーのセルは曲の時間軸に居ないので、隣は無い。
        if !self.is_session_clip(key) {
            let (start, end) = after.0;
            self.carve_clip_range(key.track_id, start, end, Some(key.clip_id));
        }
        Some((before.1, after.1))
    }
}

impl ClipContent {
    /// クリップの窓が `prev` から `next` へ動いたのに中身を合わせる: **窓の端まで届いていた中身を、新しい端まで
    /// 見せる** (「クリップの長さ = 表示の長さ」)。 合わせるものがあれば `true`。
    ///
    /// - 画像 / 映像: 端の event を広げる。 画像は同じ絵 (アニメーションはその続き)、映像は端のコマが続く。
    /// - audio: take の隠れている尻 (焼き込みの余韻など) だけを見せる。
    /// - ほかの content は何もしない (字幕はいつもクリップの窓全体に出る)。
    ///
    /// 端の手前で終わっていた中身には触らない (見えていた空白はそのまま)。 端に届いていても、content の一番端の event で
    /// なければ、広げた先には隠れていた続きが見えるだけ。
    ///
    /// 縮めた端は窓が隠すだけで足りるが、端に付いた画像 / 映像の fade は中身の側にあるので、隠れないように絵の端ごと
    /// 動かす。 この中身を見ているのが自分だけ (`alone`) のときだけで、共有しているなら窓だけが縮む。
    pub fn follow_window(&mut self, prev: Span, next: Span, alone: bool) -> bool {
        fn apply<E: TimedEvent>(events: &mut [E], spans: &[Span]) -> bool {
            let mut moved = false;
            for (ev, &(a, b)) in events.iter_mut().zip(spans) {
                if (a, b) != (ev.start(), ev.end()) {
                    let fade = ev.fade().with_edges_moved(moved_by(ev.start(), a), moved_by(b, ev.end()));
                    *ev = event_piece(ev, a, b);
                    ev.set_fade(&fade);
                    moved = true;
                }
            }
            moved
        }
        let spans = self.spans_after(prev, next, alone);
        match self {
            ClipContent::Audio(c) => apply(&mut c.events, &spans),
            ClipContent::Video(c) => apply(&mut c.events, &spans),
            ClipContent::Image(c) => apply(&mut c.events, &spans),
            ClipContent::Midi(_) | ClipContent::Text(_) | ClipContent::Automation(_) => false,
        }
    }

    /// 共有したまま [`Self::follow_window`] を掛けると、見え方 (鳴り方) が変わる範囲。
    fn touched_by_window(&self, prev: Span, next: Span) -> Vec<Span> {
        let mut touched = Vec::new();
        for (fade, (a, b)) in self.event_fades().iter().zip(self.spans_after(prev, next, false)) {
            let (start, end) = (fade.start_in_clip_beats, fade.start_in_clip_beats + fade.len_beats);
            // 広げた所と、端と一緒に動いた fade が元あった所。
            if a < start {
                touched.push((a, start + fade.visible_beats(FadeEdge::In)));
            }
            if b > end {
                touched.push((end - fade.visible_beats(FadeEdge::Out), b));
            }
        }
        touched
    }

    /// [`Self::follow_window`] の後の、各 event の区間 (event を持たない content は空)。
    fn spans_after(&self, prev: Span, next: Span, alone: bool) -> Vec<Span> {
        match self {
            ClipContent::Audio(c) => revealed_takes(&c.events, prev.1, next.1),
            ClipContent::Video(_) | ClipContent::Image(_) => overlay_spans(&self.event_fades(), prev, next, alone),
            ClipContent::Midi(_) | ClipContent::Text(_) | ClipContent::Automation(_) => Vec::new(),
        }
    }

    /// 各 event の区間と fade (event を持たない content は空)。
    fn event_fades(&self) -> Vec<EventFade> {
        match self {
            ClipContent::Audio(c) => c.events.iter().map(TimedEvent::fade).collect(),
            ClipContent::Video(c) => c.events.iter().map(TimedEvent::fade).collect(),
            ClipContent::Image(c) => c.events.iter().map(TimedEvent::fade).collect(),
            ClipContent::Midi(_) | ClipContent::Text(_) | ClipContent::Automation(_) => Vec::new(),
        }
    }

    /// クリップの time-stretch (Shift + 端 drag) で中身が伸び縮みするか。 字幕 / automation は伸縮の概念を持たず、
    /// 窓だけが変わる。
    #[must_use]
    pub fn stretches(&self) -> bool {
        match self {
            ClipContent::Midi(_) | ClipContent::Audio(_) | ClipContent::Video(_) | ClipContent::Image(_) => true,
            ClipContent::Text(_) | ClipContent::Automation(_) => false,
        }
    }

    /// クリップの time-stretch (Shift + 端 drag) を content 全体に掛ける: **content の拍の軸を
    /// `factor` 倍する** (event / note の開始拍と長さ)。 audio / 映像 / 画像は source の範囲を固定した
    /// まま時間写像を伸縮する (各 event の `apply_time_stretch`)。 伸縮の概念を持たない content
    /// ([`Self::stretches`]) と退化した倍率では何もしない。
    ///
    /// 呼び側はクリップの窓の起点 (`Clip::content_offset_beats`) も同じ `factor` 倍にする。 軸ごと
    /// 伸縮するので、窓より前に隠れている中身 (左端を trim したクリップ) も比例して写り、固定端
    /// (右端 drag なら左端) の song 上の位置は動かない。
    pub fn apply_time_stretch(&mut self, factor: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        match self {
            ClipContent::Audio(c) => c.events.iter_mut().for_each(|e| e.apply_time_stretch(factor)),
            ClipContent::Video(c) => c.events.iter_mut().for_each(|e| e.apply_time_stretch(factor)),
            ClipContent::Image(c) => c.events.iter_mut().for_each(|e| e.apply_time_stretch(factor)),
            ClipContent::Midi(c) => {
                for n in &mut c.notes {
                    n.start_beat *= factor;
                    n.duration_beats *= factor;
                }
            }
            ClipContent::Text(_) | ClipContent::Automation(_) => {}
        }
    }
}

/// 画像 / 映像の event の、窓が `prev` から `next` へ動いた後の区間 ([`ClipContent::follow_window`])。
fn overlay_spans(events: &[EventFade], prev: Span, next: Span, alone: bool) -> Vec<Span> {
    let mut spans: Vec<Span> = events.iter().map(|e| (e.start_in_clip_beats, e.start_in_clip_beats + e.len_beats)).collect();
    let first = (0..spans.len()).min_by(|&a, &b| spans[a].0.total_cmp(&spans[b].0));
    let last = (0..spans.len()).max_by(|&a, &b| spans[a].1.total_cmp(&spans[b].1));
    let (Some(first), Some(last)) = (first, last) else {
        return spans;
    };
    let (head, tail) = (spans[first].0, spans[last].1);
    if at_or_after(prev.0, head) {
        spans[first].0 = head.min(next.0);
    }
    if at_or_after(tail, prev.1) {
        spans[last].1 = tail.max(next.1);
    }
    if alone {
        // 縮める端は、両端を広げ終えてから決める (窓ごと離れた所へ移ったとき、先に縮めると消える)。
        let (f, l) = (&events[first], &events[last]);
        let rides = |ramp: f64, overhang: f64, edge: f64, window: f64| {
            ramp > 0.0 && overhang <= 0.0 && moved_by(edge, window) == 0.0
        };
        if rides(f.fade_in_beats, f.fade_in_lead_beats, head, prev.0) && cuts_span(next.0, spans[first].0, spans[first].1) {
            spans[first].0 = next.0;
        }
        if rides(l.fade_out_beats, l.fade_out_trail_beats, tail, prev.1) && cuts_span(next.1, spans[last].0, spans[last].1) {
            spans[last].1 = next.1;
        }
    }
    spans
}

/// audio event の、窓の末尾が `prev_end` から `new_end` へ動いた後の区間: `prev_end` まで鳴っていた event の take の隠れた
/// 尻を `new_end` まで見せる。
///
/// 出すのは take の中の素材だけで、source の残りへは伸ばさない。 `prev_end` より手前で終わっていた event は、見えていた
/// 無音をそのまま保つ。 次の event の頭で止める。
fn revealed_takes(events: &[AudioEvent], prev_end: f64, new_end: f64) -> Vec<Span> {
    let span = |e: &AudioEvent| (e.start(), e.end());
    let revealed = |e: &AudioEvent| {
        let (start, end) = span(e);
        if at_or_after(start, prev_end) || !at_or_after(end, prev_end) {
            return (start, end);
        }
        let limit = events.iter().map(TimedEvent::start).filter(|&s| s > start && at_or_after(s, end)).fold(new_end, f64::min);
        let grow = (limit - end).min(e.take_tail_beats);
        (start, if grow > BEAT_EPS { end + grow } else { end })
    };
    events.iter().map(revealed).collect()
}

impl EventFade {
    /// 区間の頭を `head` 拍・尻を `tail` 拍縮めた (負は広げた) 後の fade: **端に付いたランプは、長さを保って新しい端に
    /// 付く**。 端の外へ張り出しているランプ (分割の片) は元の位置に留まり、端を外へ戻した分だけ続きが見える
    /// ([`Self::narrowed`])。
    #[must_use]
    fn with_edges_moved(&self, head: f64, tail: f64) -> Self {
        let mut next = self.narrowed(head, tail);
        if self.fade_in_lead_beats <= 0.0 {
            next.fade_in_beats = self.fade_in_beats;
            next.fade_in_lead_beats = 0.0;
        }
        if self.fade_out_trail_beats <= 0.0 {
            next.fade_out_beats = self.fade_out_beats;
            next.fade_out_trail_beats = 0.0;
        }
        next
    }
}
