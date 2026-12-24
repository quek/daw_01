//! handler::note_audition — 動かしているノートの試聴 (ピアノロールのドラッグ / カーソルキーの音程変更)。
//!
//! 複数選んで動かしているときは **全部を同時に** 鳴らす。同じ鍵盤になるものは 1 音にまとめ、同時に鳴らすのは
//! [`MAX_AUDITION_KEYS`] 音まで。鳴る鍵盤の組が変わったときだけ全部を鳴らし直す。
//!
//! - ドラッグは鍵盤レーンのプレビューと同じ held-value: widget (`widgets::piano_roll::audition`) が毎フレーム
//!   [`NoteDragAudition`] を前の値と比べ、変わったフレームだけ `AppEvent::NoteDragAudition` を送る。
//! - カーソルキーは離すイベントが無いので、時間で止める one-shot ([`NUDGE_AUDITION_LEN`])。

use std::collections::{HashMap, HashSet};

use common::model::{ClipKey, Note};

use crate::handler::chord_follow_view::ClipSoundingKeys;
use crate::state::{AppData, DragAuditionState, DragCommit, HeldPreview, NoteDragAudition};

use super::note_selection::NoteEntry;
use super::notes::NUDGE_AUDITION_LEN;
use crate::note_ops::resolve_note_overlaps;

/// 同時に鳴らす鍵盤の上限。engine が 1 ブロックに受けるプレビューは 256 件 (`engine::pipeline::MAX_PREVIEWS`) で、
/// 溢れると消音ごと捨てられて音が残る。1 回の鳴らし直しは最大でこの 2 倍 (消音 + 発音) なので、2048 フレームの
/// ブロック (48kHz で約 43ms) の間に 144Hz の画面で毎フレーム変わっても (6 回) 収まる数にする。
const MAX_AUDITION_KEYS: usize = 20;

/// 鳴らす 1 音と velocity。
type Sound = (HeldPreview, u8);
/// 解決したノートと、差し替える `(content-local 拍, pitch)`。
type Entry = NoteEntry<Option<(f64, u8)>>;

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
            .map(|d| self.audition_sounds(d.notes.iter().map(|&(id, beat, pitch)| (id, Some((beat, pitch)))), d.commit))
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

    /// カーソルキーで音程が変わったとき、動かしたノートを全部短く鳴らす (Cubase の Acoustic Feedback 相当)。
    /// 主役はアンカー (最後に選んだ 1 音)。
    pub(super) fn audition_nudged_notes(&mut self, moved_ids: &[u32]) {
        let sounds = self.audition_sounds(moved_ids.iter().rev().map(|&id| (id, None)), DragCommit::InPlace);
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

    /// ノート `(packed id, 差し替える (content-local 拍, pitch))` が鳴らす音。先頭が主役で、上限で切るときも必ず残す。
    /// ロック中のクリップのノートは動かないので鳴らさない。
    fn audition_sounds(
        &self,
        notes: impl Iterator<Item = (u32, Option<(f64, u8)>)>,
        commit: DragCommit,
    ) -> Vec<Sound> {
        let shown = self.shown_pianoroll_clips();
        let entries = self.resolve_note_entries(&shown, notes);
        let mut keys: HashMap<ClipKey, Option<ClipSoundingKeys<'_>>> = HashMap::new();
        let mut sounds: Vec<Sound> = Vec::new();
        // コード追従まで解いた (移調の前の) 鍵盤。移調は同じトラックの中で組を変えないので、ここで重複を落とす。
        let mut seen: HashSet<(u32, u8)> = HashSet::new();
        for e in &entries {
            if sounds.len() >= MAX_AUDITION_KEYS {
                break;
            }
            let clip = shown[e.slot];
            let Some(note) = self.placed_note(&shown, e, commit) else { continue };
            let clip_keys = keys.entry(clip).or_insert_with(|| self.keys_after_drag(&shown, clip, &entries, commit));
            let Some(followed) = clip_keys.as_ref().and_then(|k| k.key(&note)) else { continue };
            if !seen.insert((clip.track_id, followed)) {
                continue;
            }
            if let Some(key) = self.transposed_preview_key(clip.track_id, followed) {
                let held = HeldPreview { track_id: clip.track_id, pitch: note.pitch, key: Some(key) };
                sounds.push((held, note.velocity));
            }
        }
        sounds
    }

    /// `e` のノートを、確定 (`set_note_positions` / `copy_notes`) が書く形にしたもの。
    fn placed_note(&self, shown: &[ClipKey], e: &Entry, commit: DragCommit) -> Option<Note> {
        let song = self.cur.song_doc.song();
        let mut note = song.clip_notes(song.clip_by_key(shown[e.slot])?).get(e.local)?.clone();
        let Some((beat, pitch)) = e.payload else { return Some(note) };
        // 動いていないノートは確定で送られない = Snap on Draw も掛からない。
        let moved = (beat - note.start_beat).abs() > 1e-6 || pitch != note.pitch;
        note.start_beat = beat;
        note.pitch = pitch;
        match commit {
            // linked clip で共有するノートの確定は、代表のクリップの位置のスケールで寄せる。
            DragCommit::Move if moved => note.pitch = self.drawn_note_pitch(shown[e.rep_slot], beat, pitch),
            // 複製は新しい id = 置いた時点のコードの記録を持たない。
            DragCommit::Copy => note.id = u32::MAX,
            DragCommit::Move | DragCommit::InPlace => {}
        }
        Some(note)
    }

    /// `entries` を確定した後の、クリップ `key` の鳴る鍵盤の読み口。コード追従は自分の和音を基準に動かすので、
    /// 追従するトラックでは確定後のノート (重なり解消込み) で和音を検出し直す。
    fn keys_after_drag(
        &self,
        shown: &[ClipKey],
        key: ClipKey,
        entries: &[Entry],
        commit: DragCommit,
    ) -> Option<ClipSoundingKeys<'_>> {
        let now = self.clip_sounding_keys(key.track_id, key.clip_id)?;
        if commit == DragCommit::InPlace || !now.is_active() {
            return Some(now);
        }
        let song = self.cur.song_doc.song();
        let clip = song.clip_by_key(key)?;
        let mut notes = song.clip_notes(clip).to_vec();
        let mut winners = Vec::new();
        for e in entries.iter().filter(|e| shown[e.slot] == key) {
            let Some(note) = self.placed_note(shown, e, commit) else { continue };
            let at = if commit == DragCommit::Copy {
                notes.push(note);
                notes.len() - 1
            } else {
                notes[e.local] = note;
                e.local
            };
            winners.push(u32::try_from(at).unwrap_or(u32::MAX));
        }
        resolve_note_overlaps(&mut notes, &winners);
        Some(ClipSoundingKeys::with(song, key.track_id, clip, &notes, &clip.chord_basis.notes))
    }

    /// 鳴らしている `prev` を `next` に替え、いま鳴らしている音を返す。鳴る鍵盤の組が同じなら何も送らない。
    fn replace_held_previews(&self, prev: Vec<HeldPreview>, next: &[Sound]) -> Vec<HeldPreview> {
        let same = prev.len() == next.len()
            && next.iter().all(|(n, _)| prev.iter().any(|p| (p.track_id, p.key) == (n.track_id, n.key)));
        if same {
            return prev;
        }
        for held in prev {
            self.release_held_preview(held);
        }
        // 主役を最後に送る (単音の VOICEVOX は最後の音が鳴る)。
        for &(held, velocity) in next.iter().rev() {
            if let Some(key) = held.key {
                self.send_preview_key_on(held.track_id, key, velocity);
            }
        }
        next.iter().map(|&(held, _)| held).collect()
    }
}
