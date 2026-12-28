//! v55: 字幕の中身から時間軸を無くした移行の JSON 前処理 ([`crate::model::TextContent`] の module doc)。
//!
//! v54 までの字幕の content は `{"type":"Text","events":[..]}` で、位置と長さを持つ字幕を 1 つのクリップの中に何枚でも
//! 持てた。今は 1 クリップ = 1 字幕なので、**見えていた通り・読み上げていた通り**に割る:
//!
//! - アレンジのクリップは、窓に見えている字幕 1 枚につき 1 つのクリップになる (最初の 1 枚が元の id と、元の content を
//!   継ぐ)。 fade・ミュート・「読み上げない」はクリップへ移す。同じ content の同じ字幕を見せるクリップ (リンク) は、
//!   割った後も中身を共有する。
//! - ランチャーのセルは割れない (1 マスに 1 つ、長さはループの長さ) ので、窓はそのままで、違う字幕が何枚か見えていれば
//!   文をつないで 1 枚にする。
//!
//! 1 つの content の中の字幕は重ならない前提 (旧アプリの結合は、重ならないクリップの窓で切り出して並べる)。
//!
//! 旧形 (`text` の無い Text) と新形は重ならないので冪等で、版に依らず `migrate_legacy_song` から呼ばれる。

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::model::{BEAT_EPS, ClipFade, EventFade, FadeCurve, TextContent, moved_by, spans_overlap};

/// v54 までの字幕 1 枚 (`TextEvent`)。
#[derive(Deserialize)]
struct LegacyEvent {
    #[serde(flatten)]
    subtitle: TextContent,
    event_start_in_clip_beats: f64,
    event_length_beats: f64,
    #[serde(default)]
    muted: bool,
    #[serde(default)]
    fade_in_beats: f64,
    #[serde(default)]
    fade_out_beats: f64,
    #[serde(default)]
    fade_in_curve: FadeCurve,
    #[serde(default)]
    fade_out_curve: FadeCurve,
    #[serde(default)]
    fade_in_lead_beats: f64,
    #[serde(default)]
    fade_out_trail_beats: f64,
    /// 分割の続きの片 (字幕は出すが、読み上げない)。
    #[serde(default)]
    continuation: bool,
}

impl LegacyEvent {
    fn end(&self) -> f64 {
        self.event_start_in_clip_beats + self.event_length_beats
    }

    fn fade(&self) -> EventFade {
        EventFade {
            start_in_clip_beats: self.event_start_in_clip_beats,
            len_beats: self.event_length_beats,
            fade_in_beats: self.fade_in_beats,
            fade_out_beats: self.fade_out_beats,
            fade_in_curve: self.fade_in_curve,
            fade_out_curve: self.fade_out_curve,
            fade_in_lead_beats: self.fade_in_lead_beats,
            fade_out_trail_beats: self.fade_out_trail_beats,
        }
    }
}

/// クリップの窓に見えている字幕 1 枚。
#[derive(Clone, Copy)]
struct Shown {
    /// 先頭の片 (旧 event の位置)。中身を共有するかの見分けに使う。
    first: usize,
    /// 窓の先頭 / 末尾から、この字幕が見えていない拍数。
    head_gap: f64,
    tail_gap: f64,
    fade: EventFade,
    muted: bool,
    continuation: bool,
}

/// song JSON の旧形の字幕を、1 クリップ = 1 字幕へ割る。旧形が 1 つも無ければ何もしない。
pub(super) fn migrate_subtitles_to_clips(song: &mut Value) {
    let Some(song) = song.as_object_mut() else { return };
    let mut legacy = take_legacy(song);
    if legacy.is_empty() {
        return;
    }
    let Some(mut tracks) = song.remove("tracks") else { return };
    cover_windows(&mut legacy, &tracks);
    let mut made = Made::new(song, legacy);
    for track in tracks.as_array_mut().into_iter().flatten() {
        if let Some(clips) = track.get_mut("clips").and_then(Value::as_array_mut) {
            *clips = std::mem::take(clips).into_iter().flat_map(|clip| one_clip_per_subtitle(clip, &mut made)).collect();
        }
        for cell in track.get_mut("session_clips").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(clip) = cell.get_mut("clip").and_then(Value::as_object_mut) {
                one_subtitle_in_cell(clip, &mut made);
            }
        }
    }
    song.insert("tracks".to_owned(), tracks);
    made.store(song);
}

/// 旧形の字幕の content を曲から抜き出す (字幕は開始順)。読めない event を持つ content は残す — 新形として
/// 読めないので、曲の読み込みが理由つきで失敗する (黙って消さない)。
fn take_legacy(song: &mut Map<String, Value>) -> HashMap<u64, Vec<LegacyEvent>> {
    let mut legacy = HashMap::new();
    let Some(contents) = song.get_mut("clip_contents").and_then(Value::as_object_mut) else { return legacy };
    contents.retain(|id, content| {
        if content.get("type").and_then(Value::as_str) != Some("Text") || content.get("text").is_some() {
            return true;
        }
        let events = content.get("events").map_or_else(|| Ok(Vec::new()), Vec::<LegacyEvent>::deserialize);
        let (Ok(id), Ok(mut events)) = (id.parse(), events) else { return true };
        events.sort_by(|a, b| a.event_start_in_clip_beats.total_cmp(&b.event_start_in_clip_beats));
        legacy.insert(id, events);
        false
    });
    legacy
}

/// content の最後の字幕を、その content を見せるいちばん長い窓の端まで伸ばす (v54 までの読み込みと同じ。クリップを
/// 伸ばしても event が追従していないファイルがある)。
fn cover_windows(legacy: &mut HashMap<u64, Vec<LegacyEvent>>, tracks: &Value) {
    for track in tracks.as_array().into_iter().flatten() {
        let clips = track.get("clips").and_then(Value::as_array).into_iter().flatten();
        let cells = track.get("session_clips").and_then(Value::as_array).into_iter().flatten().filter_map(|c| c.get("clip"));
        for clip in clips.chain(cells).filter_map(Value::as_object) {
            let last = content_of(clip).and_then(|id| legacy.get_mut(&id)).and_then(|events| events.last_mut());
            if let Some(last) = last {
                let reach = beats(clip, "content_offset_beats") + beats(clip, "length_beats") - last.event_start_in_clip_beats;
                last.event_length_beats = last.event_length_beats.max(reach);
            }
        }
    }
}

/// アレンジのクリップ 1 つ → 見えている字幕ごとのクリップ (旧形の字幕でなければそのまま)。何も見えていなければ、窓は
/// そのままで文の無い字幕にする。
fn one_clip_per_subtitle(clip: Value, made: &mut Made) -> Vec<Value> {
    let Some((old, shown)) = clip.as_object().and_then(|c| made.shown_in(c)) else { return vec![clip] };
    let Value::Object(mut clip) = clip else { return Vec::new() };
    if shown.is_empty() {
        clip.insert("content_id".to_owned(), made.content(old, Vec::new()).into());
        return vec![Value::Object(clip)];
    }
    let split = |(i, s): (usize, &Shown)| {
        let mut one = clip.clone();
        if i > 0 {
            one.insert("id".to_owned(), 0.into()); // 読み込みの採番 (`ensure_clip_ids`) が振る。
        }
        if s.head_gap > 0.0 || s.tail_gap > 0.0 {
            one.insert("start_beat".to_owned(), (beats(&clip, "start_beat") + s.head_gap).into());
            one.insert("content_offset_beats".to_owned(), (beats(&clip, "content_offset_beats") + s.head_gap).into());
            one.insert("length_beats".to_owned(), (beats(&clip, "length_beats") - s.head_gap - s.tail_gap).into());
        }
        put_edges(&mut one, s);
        one.insert("content_id".to_owned(), made.content(old, vec![s.first]).into());
        Value::Object(one)
    };
    shown.iter().enumerate().map(split).collect()
}

/// ランチャーのセル 1 つの字幕を 1 枚にする (窓はそのまま)。見えている字幕とミュートした字幕が混ざっていれば、見えて
/// いるものだけをつなぐ (隠れていた文を出さない)。
fn one_subtitle_in_cell(clip: &mut Map<String, Value>, made: &mut Made) {
    let Some((old, mut shown)) = made.shown_in(clip) else { return };
    if shown.iter().any(|s| !s.muted) {
        shown.retain(|s| !s.muted);
    }
    if let (Some(first), Some(last)) = (shown.first(), shown.last()) {
        put_edges(clip, &Shown { fade: first.fade.with_tail(&last.fade), ..*first });
    }
    let content = made.content(old, shown.iter().map(|s| s.first).collect());
    clip.insert("content_id".to_owned(), content.into());
}

/// クリップの窓の端に付くもの (fade / 読み上げない / ミュート) を書く。
fn put_edges(clip: &mut Map<String, Value>, shown: &Shown) {
    let fade = ClipFade::of(&shown.fade);
    if !fade.is_default()
        && let Ok(fade) = serde_json::to_value(fade)
    {
        clip.insert("fade".to_owned(), fade);
    }
    for (key, on) in [("continuation", shown.continuation), ("muted", shown.muted)] {
        if on {
            clip.insert(key.to_owned(), true.into());
        }
    }
}

/// `clip` の窓に見えている字幕。分割の続きの片は、直前の片に接して同じ字幕なら 1 枚に数える。
fn shown_in(clip: &Map<String, Value>, events: &[LegacyEvent]) -> Vec<Shown> {
    let w0 = beats(clip, "content_offset_beats");
    let w1 = w0 + beats(clip, "length_beats");
    let mut runs: Vec<(usize, EventFade)> = Vec::new();
    for (i, ev) in events.iter().enumerate() {
        if !spans_overlap((ev.event_start_in_clip_beats, ev.end()), (w0, w1)) {
            continue;
        }
        if let Some((first, run)) = runs.last_mut()
            && ev.continuation
            && (run.start_in_clip_beats + run.len_beats - ev.event_start_in_clip_beats).abs() <= BEAT_EPS
            && (&events[*first].subtitle, events[*first].muted) == (&ev.subtitle, ev.muted)
        {
            *run = run.with_tail(&ev.fade());
        } else {
            runs.push((i, ev.fade()));
        }
    }
    let cut = |(first, run): (usize, EventFade)| {
        // 窓の端から見た字幕の端 (正 = 窓の中に隙間がある、負 = 窓の外に隠れている)。
        let head = moved_by(w0, run.start_in_clip_beats);
        let tail = moved_by(run.start_in_clip_beats + run.len_beats, w1);
        Shown {
            first,
            head_gap: head.max(0.0),
            tail_gap: tail.max(0.0),
            fade: run.narrowed((-head).max(0.0), (-tail).max(0.0)),
            muted: events[first].muted,
            // 頭が窓の外に隠れていた字幕は、これまでも読み上げていない。
            continuation: events[first].continuation || head < 0.0,
        }
    };
    runs.into_iter().map(cut).collect()
}

/// 割った後の content の置き場。
struct Made {
    /// 旧 content id → 旧形の字幕。
    legacy: HashMap<u64, Vec<LegacyEvent>>,
    next_id: u64,
    /// `(旧 content id, 見せる字幕の先頭の片の並び)` → 新しい content id。同じ旧 content の同じ字幕は 1 つを共有する。
    shared: HashMap<(u64, Vec<usize>), u64>,
    /// 新しい content id → `(旧 content id, 中身)`。
    contents: HashMap<u64, (u64, TextContent)>,
}

impl Made {
    fn new(song: &Map<String, Value>, legacy: HashMap<u64, Vec<LegacyEvent>>) -> Self {
        let recorded = song.get("ids").and_then(|ids| ids.get("next_content_id")).and_then(Value::as_u64).unwrap_or(0);
        let maps = ["clip_contents", "clip_content_names"].into_iter().filter_map(|key| song.get(key)?.as_object());
        let used = maps.flat_map(Map::keys).filter_map(|id| id.parse::<u64>().ok()).chain(legacy.keys().copied());
        let next_id = recorded.max(used.max().unwrap_or(0) + 1);
        Self { legacy, next_id, shared: HashMap::new(), contents: HashMap::new() }
    }

    /// `clip` が旧形の字幕を見せているなら、その content と、窓に見えている字幕。
    fn shown_in(&self, clip: &Map<String, Value>) -> Option<(u64, Vec<Shown>)> {
        let old = content_of(clip)?;
        Some((old, shown_in(clip, self.legacy.get(&old)?)))
    }

    /// 旧 content `old` の字幕 `parts` (先頭の片の位置) を見せる content の id。何枚もあれば文をつなぎ、1 枚も無ければ
    /// 文の無い字幕。旧 content の id は最初に作った 1 つが継ぐ。
    fn content(&mut self, old: u64, parts: Vec<usize>) -> u64 {
        let key = (old, parts);
        if let Some(&id) = self.shared.get(&key) {
            return id;
        }
        let subtitles: Vec<&TextContent> =
            self.legacy.get(&old).into_iter().flat_map(|events| key.1.iter().map(|&i| &events[i].subtitle)).collect();
        let text = subtitles.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
        if subtitles.len() > 1 {
            tracing::warn!(%text, "1 つのセルに入っていた複数の字幕を 1 つにつないだ");
        }
        let look = subtitles.first().map_or_else(TextContent::default, |&first| first.clone());
        let id = if self.contents.contains_key(&old) {
            self.next_id += 1;
            self.next_id - 1
        } else {
            old
        };
        self.contents.insert(id, (old, TextContent { text, ..look }));
        self.shared.insert(key, id);
        id
    }

    /// 中身と、旧 content の名前の写しを曲へ書く。
    fn store(self, song: &mut Map<String, Value>) {
        fn object<'a>(song: &'a mut Map<String, Value>, key: &str) -> Option<&'a mut Map<String, Value>> {
            song.entry(key).or_insert_with(|| Value::Object(Map::new())).as_object_mut()
        }
        for (id, (old, subtitle)) in self.contents {
            if let Some(names) = object(song, "clip_content_names")
                && let Some(name) = names.get(&old.to_string()).cloned()
            {
                names.insert(id.to_string(), name);
            }
            if let Some(contents) = object(song, "clip_contents")
                && let Ok(content) = serde_json::to_value(crate::model::ClipContent::Text(subtitle))
            {
                contents.insert(id.to_string(), content);
            }
        }
        if let Some(ids) = object(song, "ids") {
            ids.insert("next_content_id".to_owned(), self.next_id.into());
        }
    }
}

fn beats(clip: &Map<String, Value>, key: &str) -> f64 {
    clip.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn content_of(clip: &Map<String, Value>) -> Option<u64> {
    clip.get("content_id").and_then(Value::as_u64)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::{Clip, Scene, Song, Track};

    /// v54 の字幕 1 枚。
    fn event(text: &str, start: f64, len: f64) -> Value {
        let mut event = serde_json::to_value(TextContent { text: text.into(), font_size_px: 90.0, ..TextContent::default() }).unwrap();
        let rest = json!({
            "event_start_in_clip_beats": start, "event_length_beats": len, "muted": false,
            "fade_in_beats": 0.0, "fade_out_beats": 0.0, "fade_in_curve": "Linear", "fade_out_curve": "Linear",
        });
        event.as_object_mut().unwrap().extend(rest.as_object().unwrap().clone());
        event
    }

    fn with(mut event: Value, extra: Value) -> Value {
        event.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        event
    }

    fn clip(id: u32, start: f64, len: f64, content: u32, offset: f64) -> Value {
        json!({ "id": id, "start_beat": start, "length_beats": len, "content_id": content, "content_offset_beats": offset })
    }

    /// トラック 1 本の曲を、旧形の字幕 `contents` と並びで開く (読み込みと同じ前処理と正規化)。`cells` は列 1 から順に置く。
    fn open(contents: Value, clips: Vec<Value>, cells: Vec<Value>) -> Song {
        let scenes = (1..).zip(&cells).map(|(id, _)| Scene::new(id)).collect();
        let cells: Vec<Value> =
            (1..).zip(cells).map(|(scene, clip)| json!({ "scene_id": scene, "clip": clip, "launch": {} })).collect();
        let track = Track { id: 1, next_clip_id: 50, ..Track::default() };
        let mut value = serde_json::to_value(Song { tracks: vec![track], scenes, ..Song::default() }).unwrap();
        value["tracks"][0]["clips"] = clips.into();
        value["tracks"][0]["session_clips"] = cells.into();
        value["clip_contents"] = contents;
        value["clip_content_names"] = json!({ "1": "字幕" });
        crate::project::migrate_legacy_song(&mut value);
        let once = value.clone();
        migrate_subtitles_to_clips(&mut value);
        assert_eq!(value, once, "2 度通しても変わらない");
        let mut song: Song = serde_json::from_value(value).unwrap();
        song.normalize_after_load().unwrap();
        song
    }

    fn arranged(song: &Song) -> Vec<(f64, f64, String)> {
        let text = |c: &Clip| song.clip_contents[&c.content_id].text().unwrap().text.clone();
        let mut clips: Vec<_> = song.tracks[0].clips.iter().map(|c| (c.start_beat, c.length_beats, text(c))).collect();
        clips.sort_by(|a, b| a.0.total_cmp(&b.0));
        clips
    }

    #[test]
    fn a_single_subtitle_keeps_its_clip_look_and_name() {
        let whole = with(event("題", 0.0, 4.0), json!({ "fade_in_beats": 1.0, "fade_out_beats": 2.0, "fade_out_curve": "SCurve" }));
        // 字幕は 4 拍で終わるが、クリップは 6 拍 (= 追従していない古いファイル)。
        let song = open(json!({ "1": { "type": "Text", "events": [whole] } }), vec![clip(7, 3.0, 6.0, 1, 0.0)], vec![]);
        let c = &song.tracks[0].clips[0];
        assert_eq!((c.id, c.start_beat, c.length_beats, c.content_id), (7, 3.0, 6.0, 1));
        assert_eq!(c.fade, ClipFade { in_beats: 1.0, out_beats: 2.0, out_curve: FadeCurve::SCurve, ..ClipFade::default() });
        assert!(!c.continuation && !c.muted);
        assert_eq!(song.clip_contents[&1].text().unwrap().font_size_px, 90.0);
        assert_eq!(song.content_name(1), "字幕");
    }

    #[test]
    fn a_clip_with_several_subtitles_becomes_one_clip_each() {
        let events = [event("A", 0.0, 2.0), with(event("B", 3.0, 1.0), json!({ "muted": true })), event("C", 4.0, 4.0)];
        // 窓は A の途中から C の途中まで。隙間 (2..3 拍) には何も出ない。
        let song = open(json!({ "1": { "type": "Text", "events": events } }), vec![clip(7, 10.0, 5.0, 1, 1.0)], vec![]);
        let of = |start: f64, len: f64, text: &str| (start, len, text.to_owned());
        assert_eq!(arranged(&song), vec![of(10.0, 1.0, "A"), of(12.0, 1.0, "B"), of(13.0, 2.0, "C")]);
        let clips = &song.tracks[0].clips;
        assert_eq!(clips.iter().map(|c| c.continuation).collect::<Vec<_>>(), [true, false, false], "頭の隠れた A は読まない");
        assert_eq!(clips.iter().map(|c| c.muted).collect::<Vec<_>>(), [false, true, false]);
        let ids: std::collections::HashSet<u32> = clips.iter().map(|c| c.id).collect();
        assert!(ids.len() == 3 && !ids.contains(&0) && clips[0].id == 7);
        assert!(clips.iter().all(|c| song.content_name(c.content_id) == "字幕"));
    }

    #[test]
    fn split_pieces_stay_one_subtitle_in_a_clip_and_separate_between_clips() {
        // 4 拍 fade-in の字幕を 2 拍目で割った 2 片。
        let head = with(event("A", 0.0, 2.0), json!({ "fade_in_beats": 4.0 }));
        let tail = with(event("A", 2.0, 6.0), json!({ "fade_in_beats": 4.0, "fade_in_lead_beats": 2.0, "continuation": true }));
        let contents = json!({ "1": { "type": "Text", "events": [head, tail] } });
        let clips = vec![clip(1, 0.0, 2.0, 1, 0.0), clip(2, 2.0, 6.0, 1, 2.0), clip(3, 20.0, 8.0, 1, 0.0)];
        let song = open(contents, clips, vec![]);
        let [a, b, linked] = song.tracks[0].clips.as_slice() else { panic!("{:?}", song.tracks[0].clips) };
        assert_eq!((a.continuation, b.continuation, linked.continuation), (false, true, false));
        assert_eq!((a.fade.in_beats, a.fade.in_lead_beats), (4.0, 0.0));
        assert_eq!((b.fade.in_beats, b.fade.in_lead_beats), (4.0, 2.0), "ランプの続き");
        assert_eq!((linked.length_beats, linked.fade.in_beats), (8.0, 4.0), "2 片を見せるクリップは 1 枚");
        assert_eq!(a.content_id, linked.content_id, "同じ字幕を見せるクリップはリンクのまま");
        assert_ne!(a.content_id, b.content_id, "割った片は別々に直せる");
    }

    #[test]
    fn cells_keep_their_loop_length_and_empty_clips_stay() {
        let contents = json!({
            "1": { "type": "Text", "events": [event("A", 0.0, 2.0), event("B", 2.0, 2.0)] },
            "2": { "type": "Text" },
        });
        let song = open(contents, vec![clip(1, 0.0, 4.0, 2, 0.0)], vec![clip(5, 0.0, 4.0, 1, 0.0)]);
        let cell = &song.tracks[0].session_clips[0].clip;
        assert_eq!((cell.id, cell.length_beats), (5, 4.0));
        assert_eq!(song.clip_contents[&cell.content_id].text().unwrap().text, "A B");
        assert_eq!(arranged(&song), vec![(0.0, 4.0, String::new())]);
    }

    /// セルの字幕をつないだ 1 枚は、見えていた字幕だけの文・頭・尻を持つ。同じ中身を見せるセルはリンクのまま。
    #[test]
    fn a_joined_cell_shows_only_what_was_visible() {
        let events = [
            with(event("隠", 0.0, 1.0), json!({ "muted": true, "fade_in_beats": 0.5 })),
            with(event("A", 1.0, 1.0), json!({ "fade_in_beats": 0.25, "fade_out_beats": 0.75 })),
            with(event("B", 2.0, 2.0), json!({ "fade_out_beats": 1.5 })),
        ];
        let cells = vec![clip(5, 0.0, 4.0, 1, 0.0), clip(6, 0.0, 4.0, 1, 0.0), clip(7, 0.0, 1.0, 1, 0.0)];
        let song = open(json!({ "1": { "type": "Text", "events": events } }), vec![], cells);
        let [joined, linked, hidden] = &song.tracks[0].session_clips[..] else { panic!("セルが 3 つ") };
        let text = |c: &Clip| song.clip_contents[&c.content_id].text().unwrap().text.clone();
        assert_eq!((text(&joined.clip), joined.clip.muted), ("A B".to_owned(), false));
        assert_eq!((joined.clip.fade.in_beats, joined.clip.fade.out_beats), (0.25, 1.5));
        assert_eq!(joined.clip.content_id, linked.clip.content_id);
        assert_eq!((text(&hidden.clip), hidden.clip.muted), ("隠".to_owned(), true));
    }

    /// 採番の記録が無い手書きのファイルでも、割った字幕が互いを上書きしない。`tracks` の無い曲も開ける。
    #[test]
    fn hand_written_songs_open() {
        let contents = json!({ "1": { "type": "Text", "events": [event("A", 0.0, 2.0), event("B", 2.0, 2.0)] } });
        let mut value = json!({ "tracks": [{ "id": 1, "clips": [clip(1, 0.0, 4.0, 1, 0.0)] }], "clip_contents": contents });
        migrate_subtitles_to_clips(&mut value);
        let texts: Vec<&str> = value["clip_contents"].as_object().unwrap().values().map(|c| c["text"].as_str().unwrap()).collect();
        assert_eq!(texts, ["A", "B"]);
        let mut value = json!({ "clip_contents": contents });
        migrate_subtitles_to_clips(&mut value);
        assert_eq!(value, json!({ "clip_contents": {} }));
    }
}
