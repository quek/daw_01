//! handler::note_audition — 動かしているノートの試聴 (ピアノロールのドラッグ / カーソルキーの音程変更)。
//!
//! 複数選んで動かしているときは **全部を同時に** 鳴らす。同じ鍵盤になるものは 1 音にまとめ、同時に鳴らすのは
//! [`MAX_AUDITION_KEYS`] 音まで。鳴る鍵盤の組が変わったときだけ全部を鳴らし直す。
//!
//! - ドラッグは鍵盤レーンのプレビューと同じ held-value: widget (`widgets::piano_roll::audition`) が毎フレーム
//!   [`NoteDragAudition`] を前の値と比べ、変わったフレームだけ `AppEvent::NoteDragAudition` を送る。
//! - カーソルキーは離すイベントが無いので、時間で止める one-shot ([`NUDGE_AUDITION_LEN`])。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use common::chord_follow::{OwnScope, own_chords_in};
use common::model::{ClipKey, Note, NoteLanding, Song, SourceChord};

use crate::handler::chord_follow_view::ClipSoundingKeys;
use crate::state::{AppData, DragAuditionState, HeldPreview, NoteDragAudition};

use super::notes::NUDGE_AUDITION_LEN;
use crate::note_ops::NoteKey;

/// 同時に鳴らす鍵盤の上限。engine が 1 ブロックに受けるプレビューは 256 件 (`engine::pipeline::MAX_PREVIEWS`) で、
/// 溢れると消音ごと捨てられて音が残る。1 回の鳴らし直しは最大でこの 2 倍 (消音 + 発音) なので、2048 フレームの
/// ブロック (48kHz で約 43ms) の間に 144Hz の画面で毎フレーム変わっても (6 回) 収まる数にする。
const MAX_AUDITION_KEYS: usize = 20;

/// 鳴らす 1 音と velocity。
type Sound = (HeldPreview, u8);
impl AppData {
    /// ドラッグで掴んでいるノートの発音を `next` に合わせる (`None` = 離した)。
    pub(crate) fn set_note_drag_audition(&mut self, next: Option<NoteDragAudition>) {
        if next.is_some() {
            // カーソルキーの試聴と同じ鍵盤を掴むと、その期限の消音がこちらの音を止めてしまう。
            self.expire_nudge_audition(true);
        }
        let prev = self.cur.recording.drag_audition.take().map(|a| a.held).unwrap_or_default();
        let sounds = next
            .as_ref()
            .map(|d| match d {
                NoteDragAudition::InPlace(keys) => self.audition_sounds(keys, None),
                NoteDragAudition::Placed(landing) => self.audition_landing(landing),
            })
            .unwrap_or_default();
        let held = self.replace_held_previews(prev, &sounds);
        self.cur.recording.drag_audition = next.map(|notes| DragAuditionState { notes, held });
    }

    /// 離したのを widget が見られなかったとき (ドラッグ中にピアノロールが隠れた等) の消音。`on_tick` から呼ぶ。
    pub(crate) fn release_orphaned_drag_audition(&mut self) {
        if self.cur.recording.drag_audition.is_some() && !crate::os_file_drag::primary_button_down() {
            self.set_note_drag_audition(None);
        }
    }

    /// カーソルキーで音程が変わったとき、動かしたノート (選択の並び) を全部短く鳴らす (Cubase の Acoustic
    /// Feedback 相当)。主役はアンカー (最後の 1 音)。
    pub(super) fn audition_nudged_notes(&mut self, moved: &[NoteKey]) {
        let from_anchor: Vec<NoteKey> = moved.iter().rev().copied().collect();
        let sounds = self.audition_sounds(&from_anchor, None);
        let prev = self.cur.recording.nudge_audition.take().map(|(held, _)| held).unwrap_or_default();
        let held = self.replace_held_previews(prev, &sounds);
        self.cur.recording.nudge_audition = Some((held, std::time::Instant::now() + NUDGE_AUDITION_LEN));
    }

    /// [`Self::audition_nudged_notes`] が鳴らした試聴音を、期限が来ていれば消音する
    /// (`on_tick` から毎ティック呼ばれる)。`force` は曲の差し替えと、ドラッグの試聴を始めるときの即時消音。
    pub(crate) fn expire_nudge_audition(&mut self, force: bool) {
        let now = std::time::Instant::now();
        if let Some((held, _)) = self.cur.recording.nudge_audition.take_if(|(_, due)| force || now >= *due) {
            self.replace_held_previews(held, &[]);
        }
    }

    /// `landing` を今確定したら、置いたノートが鳴らす音。コード追従はクリップの窓・重なり・記録で決まるので、置いた後の曲を
    /// 作って確定した後と同じ口で読む (編集 1 回の写しと同じ重さで、格子を越えたときだけ)。
    fn audition_landing(&self, landing: &NoteLanding) -> Vec<Sound> {
        let keys: Vec<NoteKey> = landing.placed().iter().map(|p| p.to).collect();
        if landing.is_noop() {
            return self.audition_sounds(&keys, None);
        }
        let mut song = self.cur.song_doc.song().clone();
        song.land_notes(landing.clone());
        self.audition_sounds(&keys, Some(&song))
    }

    /// ノート `keys` が鳴らす音。先頭が主役で、上限で切るときも必ず残す。ロック中のクリップのノートは動かないので
    /// 鳴らさない。歌うトラックでは、ノートのあるクリップの声で歌わせる。`after` = これから置いた後の曲で鳴らすとき。
    fn audition_sounds(&self, keys: &[NoteKey], after: Option<&Song>) -> Vec<Sound> {
        type Clips<'a> = HashMap<ClipKey, Option<(ClipSoundingKeys<'a>, HashMap<u32, &'a Note>, u32)>>;
        let song = after.unwrap_or_else(|| self.cur.song_doc.song());
        let shown = self.shown_pianoroll_clips();
        let mut own: HashMap<OwnScope, Arc<[SourceChord]>> = HashMap::new();
        let mut read = |key: ClipKey| {
            let clip = song.clip_by_key(key).filter(|_| !self.is_pianoroll_clip_locked_in(&shown, key))?;
            let keys = if after.is_some() {
                ClipSoundingKeys::of(song, key.track_id, clip, &clip.chord_basis.notes, |scope| {
                    Arc::clone(own.entry(scope).or_insert_with(|| own_chords_in(song, scope, None).into()))
                })
            } else {
                self.clip_sounding_keys(key.track_id, key.clip_id)?
            };
            Some((keys, song.clip_notes(clip).iter().map(|n| (n.id, n)).collect(), clip.speaker_id))
        };
        let mut clips: Clips<'_> = HashMap::new();
        let mut sounds: Vec<Sound> = Vec::new();
        // コード追従まで解いた (移調の前の) 鍵盤。移調は同じトラックの中で組を変えないので、ここで重複を落とす。
        let mut seen: HashSet<(u32, u8)> = HashSet::new();
        for &NoteKey { clip, note } in keys {
            if sounds.len() >= MAX_AUDITION_KEYS {
                break;
            }
            let Some((clip_keys, notes, singer)) = clips.entry(clip).or_insert_with(|| read(clip)) else { continue };
            let Some(&note) = notes.get(&note) else { continue };
            let Some(followed) = clip_keys.key(note) else { continue };
            if !seen.insert((clip.track_id, followed)) {
                continue;
            }
            if let Some(key) = self.transposed_preview_key(clip.track_id, followed) {
                let held = HeldPreview { track_id: clip.track_id, pitch: note.pitch, key: Some(key), singer: Some(*singer) };
                sounds.push((held, note.velocity));
            }
        }
        sounds
    }

    /// 鳴らしている `prev` を `next` に替え、いま鳴らしている音を返す。鳴る鍵盤と声の組が同じなら何も送らない。
    fn replace_held_previews(&self, prev: Vec<HeldPreview>, next: &[Sound]) -> Vec<HeldPreview> {
        let same = prev.len() == next.len()
            && next.iter().all(|(n, _)| prev.iter().any(|p| (p.track_id, p.key, p.singer) == (n.track_id, n.key, n.singer)));
        if same {
            return prev;
        }
        for held in prev {
            self.release_held_preview(held);
        }
        // 主役を最後に送る (単音の VOICEVOX は最後の音が鳴る)。
        for &(held, velocity) in next.iter().rev() {
            if let Some(key) = held.key {
                self.send_preview_key_on(held.track_id, key, velocity, held.singer);
            }
        }
        next.iter().map(|&(held, _)| held).collect()
    }
}
