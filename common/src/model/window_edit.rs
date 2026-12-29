//! **クリップの窓に見えている片への編集** — Inspector の値 / Auto-Fade / Auto-Crossfade の効く範囲の SSoT
//! (r.md #132 残件、2026-09-15 決定)。
//!
//! クリップは content の窓 (`docs/plan_clip_content_window.md`)。 分割の片は同じ content を別の窓で見るので、
//! クリップへの編集を content の全 event に掛けると、content を共有する反対側のクリップまで変わる。 編集は
//! **そのクリップの窓に見えている片だけ**に掛ける ([`shown_indices`])。
//!
//! 窓の中でひと続きになっている片 (同じ take の連続 = [`super::event_window::joinable`]) は 1 つの event と
//! みなす: つないで ([`joined_run`]) 編集し、元の片の切り口で切り直す ([`edit_run`])。 fade はひと続きの
//! 外側の端に付き、移調 / 逆再生 / 伸縮 mode はひと続き全体を 1 つの take として掛かるので、**分割直後に
//! 掛けても、分割前に掛けてから分割したのと同じ**になる。 表示もひと続きから読む ([`run_fade`])。
//!
//! fade はさらに、**窓に見えている端**に付く ([`EventFade::within`])。 端を縮めたり上書きしたりしたクリップでは、ひと続きの
//! 端が窓の外に隠れている。 そこのランプは鳴らないので線にも出さず、fade を書くときは窓の端で切ってから付ける
//! ([`Song::edit_clip_fades`])。

use super::event_window::{event_piece, join_into, joinable};
use super::{BEAT_EPS, Clip, ClipContent, ClipFade, ClipKey, EventFade, FadeEdge, Song, TimedEvent, at_or_after, same_beat, spans_overlap};

/// `content` が時間軸を持つ event の列 (audio / video / image) を持つなら `$c.events` で `$then` を、持たないなら `$other` を
/// 評価する。
macro_rules! on_timed_events {
    ($content:expr, $c:ident => $then:expr, _ => $other:expr) => {
        match $content {
            ClipContent::Audio($c) => $then,
            ClipContent::Video($c) => $then,
            ClipContent::Image($c) => $then,
            ClipContent::Midi(_) | ClipContent::Text(_) | ClipContent::Automation(_) => $other,
        }
    };
}
pub(super) use on_timed_events;

/// `ev` が窓 `(lo, hi)` (content-local 拍) に正の長さで見えているか。
#[must_use]
pub fn shown_in<E: TimedEvent>(ev: &E, window: (f64, f64)) -> bool {
    spans_overlap((ev.start(), ev.end()), window)
}

/// 窓 `window` に見えている event の index (開始拍順)。
#[must_use]
pub fn shown_indices<E: TimedEvent>(events: &[E], window: (f64, f64)) -> Vec<usize> {
    let targets: Vec<usize> = (0..events.len()).filter(|&i| shown_in(&events[i], window)).collect();
    sorted_by_start(events, &targets)
}

/// `targets` (順不同・重複可、範囲外は捨てる) を開始拍順にする。
#[must_use]
pub fn sorted_by_start<E: TimedEvent>(events: &[E], targets: &[usize]) -> Vec<usize> {
    let mut sorted: Vec<usize> = targets.iter().copied().filter(|&i| i < events.len()).collect();
    sorted.sort_by(|&a, &b| events[a].start().total_cmp(&events[b].start()).then(a.cmp(&b)));
    sorted.dedup();
    sorted
}

/// 選んだ `targets` のうち、fade の編集と表示の相手になる片 (開始拍順)。 Audio Editor では窓 `window` に隠れた片も
/// 選べる。 見えている片が 1 つでもあれば見えている片だけ、隠れた片だけならその片。
#[must_use]
pub fn fade_targets<E: TimedEvent>(events: &[E], targets: &[usize], window: (f64, f64)) -> Vec<usize> {
    let targets = sorted_by_start(events, targets);
    let shown: Vec<usize> = targets.iter().copied().filter(|&i| shown_in(&events[i], window)).collect();
    if shown.is_empty() { targets } else { shown }
}

/// `targets` をひと続きの片ごとに束ねる (run、各 run は開始拍順の index)。
#[must_use]
pub fn piece_runs<E: TimedEvent>(events: &[E], targets: &[usize]) -> Vec<Vec<usize>> {
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for i in sorted_by_start(events, targets) {
        match runs.last_mut() {
            Some(run) if run.last().is_some_and(|&last| joinable(&events[last], &events[i])) => run.push(i),
            _ => runs.push(vec![i]),
        }
    }
    runs
}

/// 開始拍順の index 列 `sorted` ([`shown_indices`] / [`sorted_by_start`]) の `at` 番目を含むひと続き。
/// 1 つだけ見るときの口 (毎フレームの表示で、全部を [`piece_runs`] で束ねない)。 `at` が範囲外なら空。
#[must_use]
pub fn run_around<'a, E: TimedEvent>(events: &[E], sorted: &'a [usize], at: usize) -> &'a [usize] {
    if at >= sorted.len() {
        return &[];
    }
    let joined = |i: usize| joinable(&events[sorted[i]], &events[sorted[i + 1]]);
    let head = (0..at).rev().take_while(|&i| joined(i)).last().unwrap_or(at);
    let tail = (at..sorted.len() - 1).take_while(|&i| joined(i)).last().map_or(at, |i| i + 1);
    &sorted[head..=tail]
}

/// run の片をつないだ 1 つの event。
#[must_use]
pub fn joined_run<E: TimedEvent>(events: &[E], run: &[usize]) -> Option<E> {
    let (&first, rest) = run.split_first()?;
    let mut joined = events.get(first)?.clone();
    for &i in rest {
        join_into(&mut joined, events.get(i)?);
    }
    Some(joined)
}

/// run をつないだ event の位置・長さ・両端の fade ([`joined_run`] の fade を、event を複製せずに読む口)。
#[must_use]
pub fn run_fade<E: TimedEvent>(events: &[E], run: &[usize]) -> Option<EventFade> {
    let first = events.get(*run.first()?)?.fade();
    Some(first.with_tail(&events.get(*run.last()?)?.fade()))
}

/// run を 1 つの event とみなして `f` を掛け、元の片の窓 (位置・長さ・安定 id) で切り直して書き戻す。
/// `f` は位置と長さを変えない編集 (値 / fade / 写像)。
pub fn edit_run<E: TimedEvent>(events: &mut [E], run: &[usize], f: impl FnOnce(&mut E)) {
    let Some(mut joined) = joined_run(events, run) else {
        return;
    };
    f(&mut joined);
    if let [only] = run {
        events[*only] = joined;
        return;
    }
    for &i in run {
        let orig = &events[i];
        let (start, len) = (orig.start(), orig.len_beats());
        let mut piece = event_piece(&joined, start, start + len);
        // 窓は元の値のまま (浮動小数の往復で片の端を 1 ulp も動かさない)。
        piece.set_window(start, len);
        piece.keep_identity(orig);
        events[i] = piece;
    }
}

/// `targets` をひと続きの片ごとに `f` で編集する (run ごとに 1 回)。
pub fn edit_runs<E: TimedEvent>(events: &mut [E], targets: &[usize], mut f: impl FnMut(&mut E)) {
    for run in piece_runs(events, targets) {
        edit_run(events, &run, &mut f);
    }
}

impl Clip {
    /// r.md #38: この clip の fade を **content 種別に依らず** 列挙する (`content` = この clip が見せる content)。
    ///
    /// - audio / video / image: 窓に見えている event の fade を、ひと続きの片ごとに 1 つ
    ///   (`(ひと続きの先頭の event の index, ひと続きの fade)`、開始拍順)。 分割の片は切り口に掴み所を出さず、
    ///   ひと続きの外側の端だけに出す (分割は切れ目を入れるだけ)。 区間はどれも窓の中に収まる ([`EventFade::within`])。
    /// - 字幕: クリップの窓全体に 1 つ ([`Clip::window_fade`]、index は 0)。
    /// - `Midi` / `Automation`: fade を持たないので空。
    ///
    /// 位置・長さ・両端の fade の意味は全種で同じ ([`EventFade`]) で、適用側も全部
    /// [`crate::audio_render::fade_curve_at`] を通るので、「fade をどう描き、どう掴み、どう編集するか」は content に
    /// 依存しない。 アレンジ画面の描画 / hit-test / drag はこの 1 本を SSoT にする (書き込みは [`Song::set_clip_fade`])。
    #[must_use]
    pub fn fades(&self, content: &ClipContent) -> Vec<(usize, EventFade)> {
        fn collect<E: TimedEvent>(events: &[E], window: (f64, f64)) -> Vec<(usize, EventFade)> {
            piece_runs(events, &shown_indices(events, window))
                .iter()
                .filter_map(|run| Some((*run.first()?, run_fade(events, run)?.within(window))))
                .collect()
        }
        if let ClipContent::Text(_) = content {
            return vec![(0, self.window_fade())];
        }
        on_timed_events!(content, c => collect(&c.events, self.content_window()), _ => Vec::new())
    }
}

/// ひと続き 1 つの fade の書き換え ([`Song::edit_clip_fades`])。
struct FadeEdit {
    run: Vec<usize>,
    /// 書き換える前と後の、ひと続きの区間 (fade を付け直す端は、窓の端まで縮む)。
    before: (f64, f64),
    after: (f64, f64),
    /// 付け直す端と、その端のランプ。
    edges: Vec<FadeEdge>,
    fade: EventFade,
}

impl FadeEdit {
    /// `targets` ([`fade_targets`]) のひと続きごとに、窓に見えている fade へ `f` を掛ける。 何も変わらないひと続きは
    /// 出さない。
    fn plan<E: TimedEvent>(
        events: &[E],
        window: (f64, f64),
        targets: &[usize],
        f: impl Fn(EventFade) -> EventFade,
    ) -> Vec<Self> {
        let edit = |run: Vec<usize>| {
            let whole = run_fade(events, &run)?;
            let shown = whole.within(window);
            let fade = f(shown);
            let changed = |edge: &FadeEdge| fade.ramp(*edge) != shown.ramp(*edge) || fade.curve(*edge) != shown.curve(*edge);
            let edges: Vec<FadeEdge> = [FadeEdge::In, FadeEdge::Out].into_iter().filter(changed).collect();
            let (before, seen) = (whole.span(), shown.span());
            let after = (
                if edges.contains(&FadeEdge::In) { seen.0 } else { before.0 },
                if edges.contains(&FadeEdge::Out) { seen.1 } else { before.1 },
            );
            (!edges.is_empty()).then_some(Self { run, before, after, edges, fade })
        };
        piece_runs(events, &fade_targets(events, targets, window)).into_iter().filter_map(edit).collect()
    }

    fn apply<E: TimedEvent>(&self, events: &mut [E]) {
        let (Some(&first), Some(&last)) = (self.run.first(), self.run.last()) else {
            return;
        };
        events[first] = event_piece(&events[first], self.after.0, events[first].end());
        events[last] = event_piece(&events[last], events[last].start(), self.after.1);
        edit_run(events, &self.run, |joined| {
            let fade = self.edges.iter().fold(joined.fade(), |fade, &edge| fade.with_edge(edge, &self.fade));
            joined.set_fade(&fade);
        });
    }
}

impl Song {
    /// r.md #38: クリップ `key` の fade のうち `index` のもの ([`Clip::fades`] の番号) を content 種別に依らず
    /// 書き換える ([`Self::edit_clip_fades`])。
    ///
    /// 値が変わったら `true` (`index` が窓に見えていない / fade を持たない content も `false`)。
    pub fn set_clip_fade(&mut self, key: ClipKey, index: usize, f: impl Fn(EventFade) -> EventFade) -> bool {
        fn run_of<E: TimedEvent>(events: &[E], window: (f64, f64), index: usize) -> Vec<usize> {
            let shown = shown_indices(events, window);
            shown.iter().position(|&i| i == index).map_or_else(Vec::new, |at| run_around(events, &shown, at).to_vec())
        }
        let Some((clip, content)) = self.clip_by_key(key).and_then(|c| Some((c, self.clip_contents.get(&c.content_id)?))) else {
            return false;
        };
        let run = on_timed_events!(content, c => run_of(&c.events, clip.content_window(), index), _ => Vec::new());
        self.edit_clip_fades(key, &run, f)
    }

    /// クリップ `key` の event `targets` の fade を、ひと続きごとに `f` で書き換える。 `f` には **窓に見えている** fade
    /// ([`EventFade::within`]) を渡し、戻り値の長さ / curve / ランプの張り出しを書き戻す (長さを変えるなら
    /// [`EventFade::with_beats`])。 字幕はクリップの窓の両端に 1 つだけ (`targets` は見ない)。 値が変わったら `true`。
    ///
    /// ひと続きの端が窓の外に隠れていれば、付け直す端を窓の端で切る (隠れた分は、端を伸ばせば戻る)。 そこがほかのクリップ
    /// には見えているなら、先に自分だけの中身にする。
    pub fn edit_clip_fades(&mut self, key: ClipKey, targets: &[usize], f: impl Fn(EventFade) -> EventFade) -> bool {
        let Some(clip) = self.clip_by_key(key) else {
            return false;
        };
        let (content_id, window) = (clip.content_id, clip.content_window());
        let Some(content) = self.clip_contents.get(&content_id) else {
            return false;
        };
        if let ClipContent::Text(_) = content {
            return self.clip_by_key_mut(key).is_some_and(|clip| {
                let next = ClipFade::of(&f(clip.window_fade()));
                std::mem::replace(&mut clip.fade, next) != next
            });
        }
        let edits = on_timed_events!(content, c => FadeEdit::plan(&c.events, window, targets, f), _ => Vec::new());
        if edits.is_empty() {
            return false;
        }
        let cut: Vec<(f64, f64)> =
            edits.iter().flat_map(|e| [(e.before.0, e.after.0), (e.after.1, e.before.1)]).filter(|(a, b)| a < b).collect();
        if edits.iter().any(|e| e.edges.contains(&FadeEdge::Out) && at_or_after(e.after.1, window.1)) {
            self.forget_tempo_stop(content_id, window);
        }
        // 同じ中身を同じ窓で見ているクリップには、これまでどおり一緒に効く。
        let content_id = self.own_content_before_change(content_id, &cut, |_, c| c.content_window() == window);
        if let Some(content) = self.clip_contents.get_mut(&content_id) {
            on_timed_events!(content, c => edits.iter().for_each(|e| e.apply(&mut c.events)), _ => {});
        }
        true
    }
}

/// [`Song::crossfade_adjacent`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crossfade {
    /// 境界にクロスフェードを掛けた。
    pub applied: bool,
    /// Song を書き換えた (掛けなくても、窓の端を跨ぐ片を切ったら `true`)。
    pub changed: bool,
}

/// クロスフェードの片側: 窓の端に接する片のひと続き。
struct XfadeSide<'t> {
    content_id: super::ContentId,
    run: Vec<usize>,
    /// 端の外に鳴らせる素材の拍 (前 = 尻の先 / 次 = 頭の手前)。
    room: f64,
    /// ひと続きの長さ (拍)。
    len: f64,
    reach: super::SourceReach<'t>,
}

impl Song {
    /// Auto-Crossfade の 1 ペア: 同じトラックで隣り合う audio クリップ `prev` (境界で終わる) と `next`
    /// (境界で始まる) の境界にクロスフェードを掛ける。 掛けたら `true`。
    ///
    /// **持ち方は窓の定義から決める**:
    /// - 鳴らし合う素材は、それぞれの窓の端に接する片 (のひと続き) の **take の続き** — 前のクリップは
    ///   窓の末尾で終わる片の隠れている尻を境界の先まで、次のクリップは窓の先頭から始まる片の隠れている
    ///   頭を境界の手前から鳴らす (鳴らす量は [`Self::crossfade_overhang`]、鳴らすのは `audio_clip_renderer`)。 窓の外の
    ///   別の片は鳴らさない — content を共有する 2 クリップ (分割の片) で隣の片を 2 回鳴らしていたのを直す。
    /// - 重なる区間は `[境界 - lead, 境界 + tail]` の 1 本で、前の fade-out と次の fade-in がちょうどこの
    ///   区間を覆う。 `lead` / `tail` は `xfade_beats / 2` を上限に、**鳴らせる素材がある分だけ** (take の
    ///   隠れている分 + source の残り、ランプを載せる相手側の片の長さ)。 区間を両側で揃えるので、素材が
    ///   足りない側で音量が落ち込まない。 分割の片同士は同じ素材を同じ位置で鳴らすので、分割前と同じ音になる。
    /// - 端の片が窓の端を跨いでいれば、先に窓の端で切る (切れ目を入れるだけ = 音は変わらない)。
    pub fn crossfade_adjacent(&mut self, prev: ClipKey, next: ClipKey, xfade_beats: f64) -> Crossfade {
        // 片側でも境界で鳴っていなければ掛けない (切るだけで何も掛けない編集を履歴に残さない)。 両側が鳴っていれば、
        // 跨ぐ片を切った側には take の続きがあるので、ランプの区間は必ず正の長さになる。
        if !(self.sounds_at_window_edge(prev, true) && self.sounds_at_window_edge(next, false)) {
            return Crossfade { applied: false, changed: false };
        }
        // 先に両側の端で切ってから片を探す (content を共有していると、後から切ると前に探した index がずれる)。
        let cut = self.cut_at_window_edge(prev, true) | self.cut_at_window_edge(next, false);
        if cut {
            self.head_cut_pieces(&[prev, next]);
        }
        let not_applied = Crossfade { applied: false, changed: cut };
        let tempos = super::RawTempos::of(self);
        let (Some(p), Some(n)) = (self.xfade_side(&tempos, prev, true), self.xfade_side(&tempos, next, false)) else {
            return not_applied;
        };
        let half = (xfade_beats * 0.5).max(0.0);
        let tail = half.min(p.room).min(n.len);
        let lead = half.min(n.room).min(p.len);
        let ramp = lead + tail;
        if ramp <= BEAT_EPS {
            return not_applied;
        }
        self.reserve_run(&p, |e| {
            e.reserve_take_tail(tail, &p.reach);
            (e.fade_out_beats, e.fade_out_trail_beats) = (ramp, tail);
        });
        self.reserve_run(&n, |e| {
            e.reserve_take_head(lead, &n.reach);
            (e.fade_in_beats, e.fade_in_lead_beats) = (ramp, lead);
        });
        if let Some(c) = self.clip_by_key_mut(prev) {
            c.xfade_tail_beats = tail;
            let window = c.content_window();
            self.forget_tempo_stop(p.content_id, window);
        }
        if let Some(c) = self.clip_by_key_mut(next) {
            c.xfade_lead_beats = lead;
        }
        Crossfade { applied: true, changed: true }
    }

    /// 中身 `content_id` を窓 `window` で見るクリップの右端に、fade か切れ目が付いた: テンポで止まっていたなら、そこを新しい右端に
    /// する ([`Clip::tempo_stop`])。
    fn forget_tempo_stop(&mut self, content_id: super::ContentId, window: (f64, f64)) {
        for clip in self.tracks.iter_mut().flat_map(super::Track::all_clips_mut) {
            if clip.content_id == content_id && clip.content_window() == window {
                clip.tempo_stop = None;
            }
        }
    }

    /// 接している `prev` と `next` の境界で、クロスフェードとして窓の外へ鳴らす長さ (拍) `(prev の先, next の手前)`。
    ///
    /// 掛けた印 (`Clip::xfade_*`) は、端を動かす・隣を差し替える・fade を掛け直すなどの後も残るので、鳴らすのは
    /// [`Self::crossfade_adjacent`] の置いた形のランプが**いま向かい合っているときだけ**。 印だけを見ると、覆うランプの
    /// 無い所で隣と二重に鳴る。
    #[must_use]
    pub fn crossfade_overhang(&self, prev: &Clip, next: &Clip) -> (f64, f64) {
        let marked = (prev.xfade_tail_beats > 0.0, next.xfade_lead_beats > 0.0);
        if !(marked.0 || marked.1) {
            return (0.0, 0.0);
        }
        let ramps = (self.ramp_at_window_edge(prev, FadeEdge::Out), self.ramp_at_window_edge(next, FadeEdge::In));
        let (Some((out_beats, trail)), Some((in_beats, lead))) = ramps else {
            return (0.0, 0.0);
        };
        // 素材の足りない側は張り出さない。 そのとき、相手のランプは丸ごと境界の外にある (長さは比べない: 片方だけ
        // 伸縮すると変わる)。
        let whole_outside = |beats: f64, outside: f64| outside > 0.0 && same_beat(beats, outside);
        if !((trail > 0.0 && lead > 0.0) || whole_outside(out_beats, trail) || whole_outside(in_beats, lead)) {
            return (0.0, 0.0);
        }
        (if marked.0 { trail } else { 0.0 }, if marked.1 { lead } else { 0.0 })
    }

    /// `clip` の窓の端 `edge` に接する audio の片のランプ `(長さ, 端の外へ張り出している分)`。 重なる片がいくつも接して
    /// いれば、張り出しているうち最も短いもの (無ければ張り出しの無いもの) — 長い fade の途中で割った片の続きを、
    /// クロスフェードの長さと取り違えない。
    fn ramp_at_window_edge(&self, clip: &Clip, edge: FadeEdge) -> Option<(f64, f64)> {
        let at = edge.of(clip.content_window());
        let fades = self.clip_contents.get(&clip.content_id)?.audio_events()?.iter().map(TimedEvent::fade);
        fades
            .filter(|fade| same_beat(edge.of(fade.span()), at))
            .map(|fade| fade.ramp(edge))
            .filter(|ramp| ramp.0 > 0.0)
            .min_by(|a, b| (a.1 <= 0.0).cmp(&(b.1 <= 0.0)).then(a.1.total_cmp(&b.1)))
    }

    /// クリップ `key` の窓の端 (`at_end` = 末尾、`false` = 先頭) で audio の片が鳴っているか (窓に見えている片が
    /// 端に接しているか、端を跨いでいる)。
    fn sounds_at_window_edge(&self, key: ClipKey, at_end: bool) -> bool {
        let Some(clip) = self.clip_by_key(key) else {
            return false;
        };
        let window = clip.content_window();
        let edge = if at_end { window.1 } else { window.0 };
        let Some(ClipContent::Audio(audio)) = self.clip_contents.get(&clip.content_id) else {
            return false;
        };
        audio.events.iter().filter(|e| shown_in(*e, window)).any(|e| {
            if at_end { at_or_after(e.end(), edge) } else { at_or_after(edge, e.start()) }
        })
    }

    /// クリップ `keys` の窓の両端を跨ぐ audio の片を、端で切る (切れ目を入れるだけで、どのクリップの音も変わらない)。 切ったら
    /// `true`。 逆再生のように片の全体を並べ替える編集を、見えている所だけに掛けるための前準備。
    pub fn cut_audio_at_windows(&mut self, keys: &[ClipKey]) -> bool {
        let mut cut = false;
        for &key in keys {
            cut |= self.cut_at_window_edge(key, false);
            if self.cut_at_window_edge(key, true) {
                cut = true;
                // テンポで止まっていた右端を、いまの所に決める (隠れた分は、この後の編集が掛からない別の片になる)。
                if let Some((content_id, window)) = self.clip_by_key(key).map(|c| (c.content_id, c.content_window())) {
                    self.forget_tempo_stop(content_id, window);
                }
            }
        }
        cut
    }

    /// クリップ `key` の窓の端 (`at_end` = 末尾、`false` = 先頭) を跨ぐ audio の片を端で切る。 切ったら `true`。
    fn cut_at_window_edge(&mut self, key: ClipKey, at_end: bool) -> bool {
        let Some(clip) = self.clip_by_key(key) else {
            return false;
        };
        let (content_id, (lo, hi)) = (clip.content_id, clip.content_window());
        let edge = if at_end { hi } else { lo };
        let Some(content @ ClipContent::Audio(_)) = self.clip_contents.get(&content_id) else {
            return false;
        };
        if !Self::content_crosses(content, edge) {
            return false;
        }
        // クリップの上の content を切る口は 1 本 (audio は take が片に継がれるので、記録の写しは何もしない)。
        self.cut_clip_contents(&[(key, vec![edge])]);
        true
    }

    /// クロスフェードの片側 (`at_end` = クリップの窓の末尾側、`false` = 先頭側): 窓の端に接して鳴る片の
    /// ひと続き。 無ければ `None`。
    fn xfade_side<'t>(&self, tempos: &'t super::RawTempos, key: ClipKey, at_end: bool) -> Option<XfadeSide<'t>> {
        let clip = self.clip_by_key(key)?;
        let (content_id, window) = (clip.content_id, clip.content_window());
        let edge = if at_end { window.1 } else { window.0 };
        let ClipContent::Audio(audio) = self.clip_contents.get(&content_id)? else {
            return None;
        };
        let events = &audio.events;
        let runs = piece_runs(events, &shown_indices(events, window));
        let run = runs.into_iter().find(|run| {
            let edge_of = |i: &usize| {
                let e = &events[*i];
                if at_end { e.end() } else { e.start() }
            };
            let touching = if at_end { run.last() } else { run.first() };
            touching.is_some_and(|i| same_beat(edge_of(i), edge))
        })?;
        let joined = joined_run(events, &run)?;
        let reach = self.source_reach(tempos, key, &joined);
        let room = if at_end { joined.room_after(&reach) } else { joined.room_before(&reach) };
        Some(XfadeSide { content_id, run, room, len: joined.len_beats(), reach })
    }

    /// 片側のひと続きを 1 つの event として `f` で編集する (take を伸ばしうる)。
    fn reserve_run(&mut self, side: &XfadeSide<'_>, f: impl FnOnce(&mut super::AudioEvent)) {
        if let Some(ClipContent::Audio(a)) = self.clip_contents.get_mut(&side.content_id) {
            a.growing_take(&side.run, |events| edit_run(events, &side.run, f));
        }
    }
}
