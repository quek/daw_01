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

use super::{Clip, ClipContent, Song, StretchMode, TempoStop, at_or_after};

impl Song {
    /// 曲の基本のテンポを `bpm` にし、Raw の音声クリップを合わせる (1 つの編集で。別々にすると、間で片どうしの続きが切れる)。
    /// クリップが変わったら `true`。
    pub fn set_bpm(&mut self, bpm: f32) -> bool {
        let old = std::mem::replace(&mut self.bpm, bpm);
        self.rescale_raw_clips_for_bpm(old, bpm)
    }

    /// 曲のテンポが `old_bpm` から `new_bpm` に変わった後に、Raw の音声クリップを合わせる (module doc)。
    ///
    /// 対象は event が**全部 Raw** の content と、それを見せるクリップ (ランチャーのセルも。セルは曲の時間軸に居ないので
    /// 止まらない)。content は共有されているので 1 度だけ伸縮する。1 つでも伸縮したら `true`。使えないテンポ (0 以下・
    /// 非有限) と、変わらないテンポでは何もしない。
    pub fn rescale_raw_clips_for_bpm(&mut self, old_bpm: f32, new_bpm: f32) -> bool {
        if old_bpm <= 0.0 || new_bpm <= 0.0 || !old_bpm.is_finite() || !new_bpm.is_finite() {
            return false;
        }
        let ratio = f64::from(new_bpm) / f64::from(old_bpm);
        if (ratio - 1.0).abs() < f64::EPSILON {
            return false;
        }
        let mut raw = std::collections::HashSet::new();
        for (&id, content) in &mut self.clip_contents {
            if let ClipContent::Audio(audio) = content
                && !audio.events.is_empty()
                && audio.events.iter().all(|e| e.stretch_mode == StretchMode::Raw)
            {
                audio.events.iter_mut().for_each(|e| e.scale_beats(ratio));
                raw.insert(id);
            }
        }
        for track in &mut self.tracks {
            for i in 0..track.clips.len() {
                let clip = &track.clips[i];
                // Raw でなくなったクリップの長さは拍で決まる。
                let room = raw.contains(&clip.content_id).then(|| track.next_clip_head(clip.start_beat) - clip.start_beat);
                match room {
                    Some(room) => rescale_window(&mut track.clips[i], ratio, room),
                    None => track.clips[i].tempo_stop = None,
                }
            }
            for cell in track.session_clips.iter_mut().filter(|cell| raw.contains(&cell.clip.content_id)) {
                rescale_window(&mut cell.clip, ratio, f64::INFINITY);
            }
        }
        !raw.is_empty()
    }
}

/// `clip` の窓を `ratio` 倍し、長さを `room` 拍で止める。
fn rescale_window(clip: &mut Clip, ratio: f64, room: f64) {
    let whole = (clip.length_beats + clip.tempo_hidden_beats()) * ratio;
    clip.content_offset_beats *= ratio;
    clip.raw_heads.iter_mut().for_each(|h| h.beat *= ratio);
    clip.length_beats = whole.min(room);
    clip.tempo_stop = (!at_or_after(room, whole)).then(|| TempoStop { end: clip.content_window().1, hidden: whole - room });
}
