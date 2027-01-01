//! **クリップの窓の端を動かす編集**。
//!
//! クリップは content への窓なので (`docs/plan_clip_content_window.md`)、端を動かしても中身は曲の上の同じ位置に留まる。
//! アレンジの端の drag・セルの長さとループ・録音での延長は [`Song::trim_clip`] (Shift なら中身ごと伸縮する
//! [`Song::stretch_clip`]) を通り、後始末までが 1 つの編集になる:
//!
//! - アレンジで伸ばした先に居た隣のクリップを、上書き規則で削る ([`Song::carve_clip_range`])。
//! - 端まで見えていた中身を、新しい端に合わせる ([`ClipContent::follow_window`])。
//! - fade は端と一緒に動く ([`EventFade::with_edges_moved`])。
//! - **リンクしたほかのクリップの見え方は変えない**。 中身を合わせると変わってしまうときは、先に自分だけの中身にする
//!   ([`Song::own_content_before_change`])。
//!
//! オーディオエディタとオートメーションの編集が窓からはみ出したときは [`Song::extend_clip_to`]、ピアノロールは
//! [`Song::land_notes`]。

use super::window_edit::on_timed_events;
use super::{
    BEAT_EPS, Clip, ClipContent, ClipFade, ClipKey, ContentId, EventFade, FadeEdge, Song, TimedEvent, at_or_after, cuts_span,
    event_piece, moved_by, same_beat, same_span, spans_overlap,
};

/// 区間 `(頭, 末尾)` (content-local 拍)。
type Span = (f64, f64);

impl Song {
    /// クリップ `key` の窓 (`start_beat` / `length_beats` / `content_offset_beats`) を `edit` で書き換え、後始末をする
    /// (module doc)。 窓が変わらなければ `false`。
    pub fn trim_clip(&mut self, key: ClipKey, edit: impl Fn(&mut Clip)) -> bool {
        self.trim_clips(&[key], |_, clip| edit(clip))
    }

    /// [`Self::trim_clip`] を複数のクリップへ。 同じ中身を同じ窓で見ていたクリップが同じ窓へ動くなら**一緒に**後始末し、
    /// リンクを保つ (1 つずつだと、まだ動いていない仲間の見え方を守るために切り離してしまう)。
    pub fn trim_clips(&mut self, keys: &[ClipKey], edit: impl Fn(ClipKey, &mut Clip)) -> bool {
        let mut moved: Vec<((ContentId, Span, Span), Vec<ClipKey>)> = Vec::new();
        for &key in keys {
            let Some((prev, next)) = self.move_clip_window(key, |clip| edit(key, clip)) else {
                continue;
            };
            let Some(clip) = self.clip_by_key_mut(key) else {
                continue;
            };
            // 字幕の fade はクリップの窓の端に付く (ほかの content では無し = 動かすものが無い)。
            let before = EventFade { start_in_clip_beats: prev.0, len_beats: prev.1 - prev.0, ..clip.window_fade() };
            clip.fade = ClipFade::of(&before.with_edges_moved(moved_by(prev.0, next.0), moved_by(next.1, prev.1)));
            let view = (clip.content_id, prev, next);
            // 置き場所の違う仲間は、端の拍の丸めが最下位の桁で違う。
            match moved.iter_mut().find(|((id, p, n), _)| *id == clip.content_id && same_span(*p, prev) && same_span(*n, next)) {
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
        let touched = self.clip_contents.get(&content_id).map(|c| c.touched_by_window(prev, next)).unwrap_or_default();
        let content_id = self.own_content_before_change(content_id, &touched, |key, _| linked.contains(&key));
        let alone = self.clip_content_refcount(content_id) <= linked.len();
        if let Some(content) = self.clip_contents.get_mut(&content_id) {
            content.follow_window(prev, next, alone);
        }
    }

    /// 中身 `content_id` の範囲 `touched` (content-local 拍) を変える前の口: `is_ours` でないクリップにもそこが見えているなら、
    /// 中身を複製して `is_ours` のクリップだけのものにする (`is_ours` どうしのリンクは保つ)。 返り値は変えてよい中身。
    /// テンポで止まって隠れている所 ([`Clip::tempo_stop`]) は、テンポを戻すと見えるので、見えている所に数える。
    pub(super) fn own_content_before_change(
        &mut self,
        content_id: ContentId,
        touched: &[Span],
        is_ours: impl Fn(ClipKey, &Clip) -> bool,
    ) -> ContentId {
        let mut ours = Vec::new();
        let mut seen_by_others = false;
        for track in &self.tracks {
            for clip in track.all_clips().filter(|c| c.content_id == content_id) {
                let key = ClipKey { track_id: track.id, clip_id: clip.id };
                if is_ours(key, clip) {
                    ours.push(key);
                } else {
                    let (start, end) = clip.content_window();
                    let window = (start, end + clip.tempo_hidden_beats());
                    seen_by_others |= touched.iter().any(|t| spans_overlap(*t, window));
                }
            }
        }
        if seen_by_others {
            self.unshare_clips(&ours);
        }
        ours.first().and_then(|&key| self.clip_by_key(key)).map_or(content_id, |c| c.content_id)
    }

    /// time-stretch: クリップ `key` の窓を `edit` で新しい長さにし、中身をその長さへ伸縮する。 伸縮の概念を持たない中身
    /// (字幕) では [`Self::trim_clip`] と同じ。
    ///
    /// 伸縮は **content の拍の軸と窓の起点を同じ倍率にする** ことで行う ([`ClipContent::apply_time_stretch`])。 fade も軸の上に
    /// あるので、形を保ったまま一緒に伸び縮みする。
    /// 固定端 (右端の drag なら左端) は動かない。 共有している中身は先に独立させる — 同じ中身を別の長さで見る
    /// クリップを巻き込まない。
    pub fn stretch_clip(&mut self, key: ClipKey, edit: impl Fn(&mut Clip)) -> bool {
        let stretches = self.clip_by_key(key).is_some_and(|c| {
            c.length_beats > BEAT_EPS && self.clip_contents.get(&c.content_id).is_some_and(ClipContent::stretches)
        });
        if !stretches {
            return self.trim_clip(key, edit);
        }
        let origin = self.clip_by_key(key).map_or(0.0, Clip::content_origin_beat);
        let Some((prev, _)) = self.move_clip_window(key, edit) else {
            return false;
        };
        self.unshare_clip(key);
        let is_cell = self.is_session_clip(key);
        let Some(clip) = self.clip_by_key(key) else {
            return false;
        };
        let factor = clip.length_beats / (prev.1 - prev.0);
        // 伸ばす前に鳴っていた場所。
        let tempos = super::RawTempos::of(self);
        let stretched = self.stretched_content(clip, if is_cell { 0.0 } else { origin }, tempos.for_clip(is_cell), factor);
        let content_id = clip.content_id;
        if let Some((content, stretched)) = self.clip_contents.get_mut(&content_id).zip(stretched) {
            *content = stretched;
        }
        if let Some(clip) = self.clip_by_key_mut(key) {
            clip.content_offset_beats = prev.0 * factor;
            clip.stretch_raw_heads(factor);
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
            new_end = new_end.min(track.next_clip_head(start));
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
    /// - audio: take の隠れている頭と尻 (縮めて隠した分、焼き込みの余韻など) だけを見せる。 source の残りへは伸ばさない。
    /// - ほかの content は何もしない (字幕はいつもクリップの窓全体に出る)。
    ///
    /// 端の手前で終わっていた中身には触らない (見えていた空白はそのまま)。 端に届いていても、画像 / 映像では content の一番端の
    /// event でなければ、広げた先には隠れていた続きが見えるだけ。 どれも隣の event の手前で止まる。
    ///
    /// 縮めた端は窓が隠すだけで足りるが、端に付いた fade は中身の側にあるので、隠れないように event の端ごと動かす。 この
    /// 中身を見ているのが自分だけ (`alone`) のときだけで、共有しているなら窓だけが縮む (そこの fade は、線からも音からも
    /// 消える)。 音声では、端が event を丸ごと通り過ぎたら、前に端と一緒に縮めた分の音を event へ戻し、
    /// 途中まで引き戻したら fade をその端に付ける (何度に分けて動かしても、結果は最後の端の位置だけで決まる)。
    pub fn follow_window(&mut self, prev: Span, next: Span, alone: bool) -> bool {
        let spans = self.spans_after(prev, next, alone);
        self.move_events_to(&spans)
    }

    /// [`Self::follow_window`] を掛けた写し。合わせるものが無ければ `None` (写しも作らない)。
    #[must_use]
    pub fn following_window(&self, prev: Span, next: Span, alone: bool) -> Option<Self> {
        let spans = self.spans_after(prev, next, alone);
        let moves = on_timed_events!(self, c => c.events.iter().zip(&spans).any(|(e, &s)| (e.start(), e.end()) != s), _ => false);
        moves.then(|| {
            let mut moved = self.clone();
            moved.move_events_to(&spans);
            moved
        })
    }

    /// 各 event の区間を `spans` (events と同じ並び) へ動かす。fade は端と一緒に動く。1 つでも動いたら `true`。
    fn move_events_to(&mut self, spans: &[Span]) -> bool {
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
        on_timed_events!(self, c => apply(&mut c.events, spans), _ => false)
    }

    /// 共有したまま [`Self::follow_window`] を掛けると、見え方 (鳴り方) が変わる範囲。
    fn touched_by_window(&self, prev: Span, next: Span) -> Vec<Span> {
        let mut touched = Vec::new();
        let fades: Vec<EventFade> = on_timed_events!(self, c => c.events.iter().map(TimedEvent::fade).collect(), _ => Vec::new());
        for (fade, (a, b)) in fades.iter().zip(self.spans_after(prev, next, false)) {
            let (start, end) = fade.span();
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
        let events: Vec<EventFade> =
            on_timed_events!(self, c => c.events.iter().map(TimedEvent::fade).collect(), _ => Vec::new());
        let mut spans: Vec<Span> = events.iter().map(EventFade::span).collect();
        for (i, (head, tail)) in self.room_outside(&events, prev).into_iter().enumerate() {
            let (start, end) = spans[i];
            let others = || events.iter().enumerate().filter(move |(j, _)| *j != i).map(|(_, e)| e.span());
            let head_limit = others().map(|o| o.1).filter(|&e| e < end && at_or_after(start, e)).fold(next.0, f64::max);
            let tail_limit = others().map(|o| o.0).filter(|&s| s > start && at_or_after(s, end)).fold(next.1, f64::min);
            if head.min(start - head_limit) > BEAT_EPS {
                spans[i].0 = head_limit.max(start - head);
            }
            if tail.min(tail_limit - end) > BEAT_EPS {
                spans[i].1 = tail_limit.min(end + tail);
            }
        }
        if alone {
            // 縮める端は、両端を広げ終えてから決める (窓ごと離れた所へ移ったとき、先に縮めると消える)。
            for (i, event) in events.iter().enumerate() {
                let (start, end) = event.span();
                let (head, tail) = self.hidden_take(i);
                let others = || events.iter().enumerate().filter(move |(j, _)| *j != i).map(|(_, e)| e.span());
                let span = &mut spans[i];
                // 端に付いているか、前の窓に丸ごと隠れていた音声の fade。
                let audio = matches!(self, ClipContent::Audio(_));
                let came_back = |edge, own, hidden: bool| audio && hidden && event.fades_at(edge, own);
                if event.fades_at(FadeEdge::In, prev.0) || came_back(FadeEdge::In, start, at_or_after(prev.0, end)) {
                    if cuts_span(next.0, span.0, span.1) {
                        span.0 = next.0;
                    } else if at_or_after(next.0, end) {
                        let ends = others().map(|o| o.1).filter(|&e| e < end && at_or_after(start, e));
                        span.0 = ends.fold(start - head, f64::max).min(start);
                    }
                }
                if event.fades_at(FadeEdge::Out, prev.1) || came_back(FadeEdge::Out, end, at_or_after(start, prev.1)) {
                    if cuts_span(next.1, span.0, span.1) {
                        span.1 = next.1;
                    } else if at_or_after(start, next.1) {
                        let starts = others().map(|o| o.0).filter(|&s| s > start && at_or_after(s, end));
                        span.1 = starts.fold(end + tail, f64::min).max(end);
                    }
                }
            }
        }
        spans
    }

    /// event `i` が頭と尻に隠している長さ (拍)。 覚えているのは audio の take だけで、絵は 0。
    fn hidden_take(&self, i: usize) -> (f64, f64) {
        let ClipContent::Audio(c) = self else { return (0.0, 0.0) };
        c.events.get(i).map_or((0.0, 0.0), |e| (e.take_head_beats.max(0.0), e.take_tail_beats.max(0.0)))
    }

    /// 窓 `prev` の端まで見えていた各 event を、頭と尻からどれだけ外へ広げられるか (拍)。 届いていなければ 0。
    fn room_outside(&self, events: &[EventFade], prev: Span) -> Vec<(f64, f64)> {
        let reach = |span: Span| (at_or_after(prev.0, span.0), at_or_after(span.1, prev.1));
        if let ClipContent::Audio(c) = self {
            let room = |e: &super::AudioEvent| {
                let (head, tail) = reach((e.start(), e.end()));
                let seen = spans_overlap((e.start(), e.end()), prev);
                (if head && seen { e.take_head_beats } else { 0.0 }, if tail && seen { e.take_tail_beats } else { 0.0 })
            };
            return c.events.iter().map(room).collect();
        }
        // 絵はどこまでも続くので、広げるのは一番端の event だけ。 端に fade が付いているなら、そこが絵の端として動く。
        let first = events.iter().map(|e| e.span().0).fold(f64::INFINITY, f64::min);
        let last = events.iter().map(|e| e.span().1).fold(f64::NEG_INFINITY, f64::max);
        let room = |e: &EventFade| {
            let ((start, end), (head, tail)) = (e.span(), reach(e.span()));
            let head = head && (start <= first || e.fades_at(FadeEdge::In, prev.0));
            let tail = tail && (end >= last || e.fades_at(FadeEdge::Out, prev.1));
            (if head { f64::INFINITY } else { 0.0 }, if tail { f64::INFINITY } else { 0.0 })
        };
        events.iter().map(room).collect()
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
                    n.feel.strum *= factor;
                    n.feel.timing *= factor;
                }
            }
            ClipContent::Text(_) | ClipContent::Automation(_) => {}
        }
    }
}

impl EventFade {
    /// 端 `edge` が拍 `at` にあって、そこに fade が付いているか (端の外へ張り出しているランプは、端に付いていない)。
    fn fades_at(&self, edge: FadeEdge, at: f64) -> bool {
        let (beats, outside) = self.ramp(edge);
        beats > 0.0 && outside <= 0.0 && same_beat(edge.of(self.span()), at)
    }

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
