//! **曲のテンポを変えたときの、Raw の音声クリップの追従**。
//!
//! [`StretchMode::Raw`] は source を元の速さで鳴らすので、テンポが変わっても長さは秒で変わらず、拍で数えた長さが変わる
//! (Ableton の Warp off / Bitwig の Raw と同じ)。頭の拍は動かず、右へ伸び縮みする。ほかの伸縮 mode は拍で決まるので
//! 変わらない。
//!
//! アレンジのクリップどうしは重ならないので、伸びたクリップは**次のクリップの頭で止まり**、隠れた残りを [`Clip::tempo_stop`]
//! に覚えておく。計算し直すのはテンポを変えたときだけ: 次のクリップを消したり動かしたりしても長さは変わらない (右端を手で
//! 伸ばすか、次にテンポを変えると、空いている所まで戻る)。
//!
//! 止まるのは窓だけで、中身は触らない (だからテンポを戻すと必ず元に戻る)。隠れた右端の fade とクロスフェードは、上書きで
//! 右端を削られたときと同じく、止まっている間は鳴りも見えもしない。
//!
//! 覚えた長さは、クリップの右端が止めた所にある間だけ使う。右端がほかの所に居れば (手で動かす・上書きで削る・割った前の片・
//! 中身ごとの伸縮)、次のテンポ変更はそこをクリップの右端とみなす。右端が動かなくても、そこを端と決める編集 (fade / クロスフェードを付ける・焼く) と、
//! 次のクリップを持たないランチャーのセルへ置いたときは、記録を消す。
//!
//! クリップの窓が付いて行くのは、アレンジのクリップが見せる中身が全部 Raw のときだけ。ほかの中身 (伸縮する音と混ざった中身・セルだけが
//! 見せる中身) では、**Raw の音だけ**が、見えている頭の拍を動かさずに右へ伸び縮みする: 音は置いた拍で鳴り始めて最後まで鳴り、
//! クリップとセル (ループ) の長さは変わらない。動かない拍は窓ごとに違うので、同じ中身を違う窓で見るクリップは、合わなくなるものだけ
//! 中身を分ける。
//!
//! わかっている限界: 割った Raw の片の一部だけを伸縮する mode に替えてから BPM を下げると、クリップの窓が縮まないので、手前のクリップの
//! 空きに続きの片が入り、後ろのクリップと同じ素材が 2 回鳴ることがある。窓も縮めると、混ざっている伸縮する音が切れる。

use std::collections::HashSet;

use super::{
    AudioEvent, Clip, ClipContent, ClipKey, ContentId, MediaRemap, Song, StretchMode, TempoStop, at_or_after, event_window::TimedEvent, same_beat, spans_overlap,
};

impl Song {
    /// 曲の基本のテンポを `bpm` にし、Raw の音声クリップを合わせる (1 つの編集で。別々にすると、間で片どうしの続きが切れる)。
    /// クリップが変わったら `true`。
    pub fn set_bpm(&mut self, bpm: f32) -> bool {
        let old = std::mem::replace(&mut self.bpm, bpm);
        self.rescale_raw_clips_for_bpm(old, bpm)
    }

    /// 曲のテンポが `old_bpm` から `new_bpm` に変わった後に、Raw の音声クリップを合わせる (module doc)。
    ///
    /// content は共有されているので 1 度だけ伸縮する。1 つでも伸縮したら `true`。使えないテンポ (0 以下・非有限) と、変わらない
    /// テンポでは何もしない。
    pub fn rescale_raw_clips_for_bpm(&mut self, old_bpm: f32, new_bpm: f32) -> bool {
        if old_bpm <= 0.0 || new_bpm <= 0.0 || !old_bpm.is_finite() || !new_bpm.is_finite() {
            return false;
        }
        let ratio = f64::from(new_bpm) / f64::from(old_bpm);
        if (ratio - 1.0).abs() < f64::EPSILON {
            return false;
        }
        let raw = |e: &AudioEvent| e.stretch_mode == StretchMode::Raw;
        let arranged: HashSet<ContentId> = self.tracks.iter().flat_map(|t| &t.clips).map(|c| c.content_id).collect();
        let with_raw = self.clip_contents.iter().filter(|(_, c)| c.audio_events().is_some_and(|e| e.iter().any(raw)));
        let mut with_raw: Vec<ContentId> = with_raw.map(|(&id, _)| id).collect();
        with_raw.sort_unstable();
        // 軸ごと伸縮した中身。
        let mut whole = HashSet::new();
        for &id in &with_raw {
            let Some(events) = self.clip_contents.get(&id).and_then(ClipContent::audio_events) else { continue };
            let by_axis = arranged.contains(&id) && events.iter().all(raw);
            if by_axis {
                whole.insert(id);
            }
            self.rescale_raw_events(id, ratio, by_axis);
        }
        for track in &mut self.tracks {
            for i in 0..track.clips.len() {
                let clip = &track.clips[i];
                // Raw でなくなったクリップの長さは拍で決まる。
                let room = whole.contains(&clip.content_id).then(|| track.next_clip_head(clip.start_beat) - clip.start_beat);
                match room {
                    Some(room) => rescale_window(&mut track.clips[i], ratio, room),
                    None => track.clips[i].tempo_stop = None,
                }
            }
            for cell in track.session_clips.iter_mut().filter(|cell| whole.contains(&cell.clip.content_id)) {
                cell.clip.content_offset_beats *= ratio;
                cell.clip.stretch_raw_heads(ratio);
            }
        }
        !with_raw.is_empty()
    }

    /// 中身 `content` の Raw の音を `ratio` 倍する。`by_axis` なら軸ごと (アレンジのクリップの窓も一緒に伸縮する)、でなければ、見る窓ごとに
    /// 見えている頭の拍を動かさずに。
    ///
    /// 中身は共有したまま伸縮し、それでは自分の窓で同じ音にならないクリップだけを、別の中身へ分ける。
    fn rescale_raw_events(&mut self, content: ContentId, ratio: f64, by_axis: bool) {
        let Some(before) = self.clip_contents.get(&content).and_then(ClipContent::audio_events).map(<[_]>::to_vec) else { return };
        let of_track = |t: &super::Track| {
            let key = |c: &Clip| (ClipKey { track_id: t.id, clip_id: c.id }, c.content_id, c.content_window());
            // 軸ごと伸縮する中身のアレンジのクリップは、窓が付いて来る。
            let clips: Vec<_> = t.clips.iter().filter(|_| !by_axis).chain(t.session_clips.iter().map(|c| &c.clip)).map(key).collect();
            clips
        };
        let viewers: Vec<_> = self.tracks.iter().flat_map(of_track).filter(|(_, id, _)| *id == content).collect();
        let scaled = |window| rescaled(&before, ratio, window);
        // (中身, 伸縮した音, 軸ごと伸縮したか)。
        let mut variants: Vec<(ContentId, Vec<AudioEvent>, bool)> = Vec::new();
        if by_axis {
            let mut events = before.clone();
            events.iter_mut().for_each(|e| e.scale_beats(ratio));
            variants.push((content, events, true));
        } else if viewers.is_empty() {
            variants.push((content, scaled(None), false));
        }
        for (key, _, window) in viewers {
            let own = scaled(Some(window));
            let seen_in = |axis: bool| if axis { (window.0 * ratio, window.0 * ratio + window.1 - window.0) } else { window };
            let fits = variants.iter().position(|(_, events, axis)| looks_same((events, seen_in(*axis)), (&own, window)));
            let at = fits.unwrap_or_else(|| {
                let id = if variants.is_empty() { content } else { self.fork_content(content) };
                variants.push((id, own, false));
                variants.len() - 1
            });
            let (id, events, axis) = &variants[at];
            if let Some(clip) = self.clip_by_key_mut(key) {
                clip.content_id = *id;
                if !axis {
                    move_raw_heads(clip, (&before, events), ratio);
                }
            }
        }
        for (id, events, _) in variants {
            if let Some(ClipContent::Audio(audio)) = self.clip_contents.get_mut(&id) {
                // 分けた中身の、写した元の記録は残す。
                for (e, now) in audio.events.iter_mut().zip(events) {
                    *e = AudioEvent { take_origins: std::mem::take(&mut e.take_origins), ..now };
                }
            }
        }
    }
}

impl Clip {
    /// 写し (窓と錨は、写した時の中身 `copied` に合わせてある) を、いまの中身 `now` に合わせる。写した後に曲のテンポが変わって
    /// 中身が軸ごと伸縮していれば、窓も元のクリップと同じに伸縮する。`room` = 次のクリップの頭までの拍 (セルは `None`: 長さは
    /// テンポで変わらない)。`media` は [`Self::fit_raw_heads`]。
    pub fn fit_to_content(&mut self, copied: &ClipContent, now: &ClipContent, media: &MediaRemap, room: Option<f64>) {
        match (axis_ratio(copied, now), room) {
            (Some(ratio), Some(room)) => rescale_window(self, ratio, room),
            (Some(ratio), None) => {
                self.content_offset_beats *= ratio;
                self.stretch_raw_heads(ratio);
            }
            (None, _) => self.fit_raw_heads(copied, now, media),
        }
    }
}

/// `now` が、Raw の音だけの中身 `was` を軸ごと伸縮したものなら、その倍率。
fn axis_ratio(was: &ClipContent, now: &ClipContent) -> Option<f64> {
    let (was, now) = (was.audio_events()?, now.audio_events()?);
    let ratio = now.first()?.event_length_beats / was.first()?.event_length_beats;
    let same = |(a, b): (&AudioEvent, &AudioEvent)| {
        let near = |x: f64, y: f64| (x * ratio - y).abs() <= 1e-6 * y.abs().max(1.0);
        let fits = near(a.event_start_in_clip_beats, b.event_start_in_clip_beats)
            && near(a.event_length_beats, b.event_length_beats)
            && near(a.take_head_beats, b.take_head_beats);
        let read = |e: &AudioEvent| (e.id, e.source_id, e.source_start_frames, e.source_end_frames, e.reversed, e.pitch_semitones.to_bits());
        a.stretch_mode == StretchMode::Raw && b.stretch_mode == StretchMode::Raw && read(a) == read(b) && fits
    };
    let scaled = ratio.is_finite() && ratio > 0.0 && !same_beat(ratio, 1.0);
    (scaled && was.len() == now.len() && was.iter().zip(now).all(same)).then_some(ratio)
}

/// `was` を `now` へ伸縮した Raw の音の錨の拍を、音と同じに動かす。
fn move_raw_heads(clip: &mut Clip, (was, now): (&[AudioEvent], &[AudioEvent]), ratio: f64) {
    for head in &mut clip.raw_heads {
        let moved = was.iter().zip(now).find(|(e, _)| e.id == head.event && e.stretch_mode == StretchMode::Raw);
        if let Some((was, now)) = moved {
            head.beat = now.event_start_in_clip_beats + (head.beat - was.event_start_in_clip_beats) * ratio;
        }
    }
}

/// `events` の Raw の音だけを、`window` に見えている頭の拍を動かさずに `ratio` 倍したもの (割ったままつながっている片は、片ごとに
/// 音程などを変えてあっても、1 つの音として)。頭の素材は錨が持つので、変わらない。
///
/// 縮んで窓に空きができれば、割った続きの片が入って来る (割っていない音と同じ)。片を窓の外で待たせると、BPM を上げて外へ出た片が、
/// 戻しても戻らない。
fn rescaled(events: &[AudioEvent], ratio: f64, window: Option<(f64, f64)>) -> Vec<AudioEvent> {
    let mut out = events.to_vec();
    let raw: Vec<usize> = (0..events.len()).filter(|&i| events[i].stretch_mode == StretchMode::Raw).collect();
    for run in cut_runs(events, raw) {
        let sound = (events[run[0]].start(), events[run[run.len() - 1]].end());
        let at = match window {
            Some(w) if spans_overlap(sound, w) => w.0.max(sound.0),
            // 窓より前に隠れた音は、伸びても窓へ入らないように、終わりを動かさない。
            Some(w) if at_or_after(w.0, sound.1) => sound.1,
            _ => sound.0,
        };
        for i in run {
            out[i].scale_beats(ratio);
            out[i].event_start_in_clip_beats = at + (events[i].start() - at) * ratio;
        }
    }
    out
}

/// `raw` の event を、1 つの音から割ってつながったままの片ごとに束ねる。
fn cut_runs(events: &[AudioEvent], mut raw: Vec<usize>) -> Vec<Vec<usize>> {
    raw.sort_by(|&a, &b| events[a].start().total_cmp(&events[b].start()));
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for i in raw {
        let next = &events[i];
        let follows = |run: &&mut Vec<usize>| {
            let last = &events[run[run.len() - 1]];
            same_beat(last.end(), next.start()) && (last.take_key(), last.source_id) == (next.take_key(), next.source_id)
        };
        match runs.iter_mut().rev().find(follows) {
            Some(run) => run.push(i),
            None => runs.push(vec![i]),
        }
    }
    runs
}

/// 同じ音を伸縮した 2 つが、それぞれの窓から見て同じか。
fn looks_same((a, from_a): (&[AudioEvent], (f64, f64)), (b, from_b): (&[AudioEvent], (f64, f64))) -> bool {
    a.iter().zip(b).all(|(a, b)| {
        let seen = |e: &AudioEvent, w: (f64, f64)| spans_overlap((e.start(), e.end()), w);
        seen(a, from_a) == seen(b, from_b) && (!seen(a, from_a) || same_beat(a.start() - from_a.0, b.start() - from_b.0))
    })
}

/// `clip` の窓を `ratio` 倍し、長さを `room` 拍で止める。
fn rescale_window(clip: &mut Clip, ratio: f64, room: f64) {
    let whole = (clip.length_beats + clip.tempo_hidden_beats()) * ratio;
    clip.content_offset_beats *= ratio;
    clip.stretch_raw_heads(ratio);
    clip.length_beats = whole.min(room);
    clip.tempo_stop = (!at_or_after(room, whole)).then(|| TempoStop { end: clip.content_window().1, hidden: whole - room });
}
