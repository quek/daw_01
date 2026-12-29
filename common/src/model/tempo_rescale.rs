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
//! クリップとセル (ループ) の長さは変わらない。

use std::collections::{HashMap, HashSet};

use super::{AudioContent, AudioEvent, Clip, ClipContent, ContentId, Song, StretchMode, TempoStop, at_or_after, piece_runs, run_fade, spans_overlap};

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
        let mut windows: HashMap<ContentId, Vec<(f64, f64)>> = HashMap::new();
        for clip in self.tracks.iter().flat_map(super::Track::all_clips) {
            windows.entry(clip.content_id).or_default().push(clip.content_window());
        }
        // 軸ごと伸縮した中身。
        let mut whole = HashSet::new();
        let mut changed = false;
        for (&id, content) in &mut self.clip_contents {
            let ClipContent::Audio(audio) = content else { continue };
            if !audio.events.iter().any(raw) {
                continue;
            }
            changed = true;
            if arranged.contains(&id) && audio.events.iter().all(raw) {
                audio.events.iter_mut().for_each(|e| e.scale_beats(ratio));
                whole.insert(id);
            } else {
                rescale_raw_events(audio, ratio, windows.get(&id).map_or(&[], Vec::as_slice));
            }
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
        changed
    }
}

/// 中身 `audio` の Raw の音だけを、`windows` に見えている頭の拍を動かさずに `ratio` 倍する (ひと続きの片は 1 つの音として)。頭の素材は
/// 錨が持つので、変わらない。
fn rescale_raw_events(audio: &mut AudioContent, ratio: f64, windows: &[(f64, f64)]) {
    let raw: Vec<usize> = (0..audio.events.len()).filter(|&i| audio.events[i].stretch_mode == StretchMode::Raw).collect();
    for run in piece_runs(&audio.events, &raw) {
        let Some(fade) = run_fade(&audio.events, &run) else { continue };
        let sound = fade.span();
        // 見る窓がいくつもあれば、いちばん手前に見えている頭。
        let shown = windows.iter().filter(|&&w| spans_overlap(sound, w)).map(|w| w.0.max(sound.0));
        let at = shown.reduce(f64::min).unwrap_or(sound.0);
        for i in run {
            audio.events[i].scale_beats(ratio);
            audio.events[i].event_start_in_clip_beats += at * (1.0 - ratio);
        }
    }
}

/// `clip` の窓を `ratio` 倍し、長さを `room` 拍で止める。
fn rescale_window(clip: &mut Clip, ratio: f64, room: f64) {
    let whole = (clip.length_beats + clip.tempo_hidden_beats()) * ratio;
    clip.content_offset_beats *= ratio;
    clip.stretch_raw_heads(ratio);
    clip.length_beats = whole.min(room);
    clip.tempo_stop = (!at_or_after(room, whole)).then(|| TempoStop { end: clip.content_window().1, hidden: whole - room });
}
