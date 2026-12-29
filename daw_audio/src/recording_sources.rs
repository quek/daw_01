//! 素材の id → 録音中のメモリの表 (`docs/plan_session_cell_recording.md` §4.2 / §4.4)。
//!
//! 曲の素材をファイルから decode する前に、ここを引く。ここにある素材は decode 済みと数えるので、書きかけの WAV は読まない。
//! 引くのは **パスではなく id**: 録音中に別の場所へ保存すると、曲の側のパスが変わる。
//!
//! 変えるのは recv loop だけで、変わるたびに作り直した snapshot を
//! [`crate::engine_shared::ProjectShared::recording_sources`] に置く。読むのは off-RT だけ (RT は compile の結果を読む)。

use std::collections::HashMap;
use std::sync::Arc;

use common::model::{AudioSourceId, ClipKey, Song};

use crate::audio_source::TakeMemory;

#[derive(Clone)]
struct Recording {
    /// この録音のセル (仮のものも、本物になった後も同じ)。clip の番号はトラックごとなので、トラックと組で指す。
    cell: ClipKey,
    memory: Arc<TakeMemory>,
    /// 仮のセルの載った曲が、もう届いた。
    seen: bool,
}

#[derive(Clone, Default)]
pub struct RecordingSources(HashMap<AudioSourceId, Recording>);

impl RecordingSources {
    pub fn get(&self, id: AudioSourceId) -> Option<&Arc<TakeMemory>> {
        self.0.get(&id).map(|r| &r.memory)
    }

    /// 録音を 1 つ足した表。**仮のセルの載った曲が届くより先に**置くこと (後だと、まだ無い WAV を decode しに行く)。
    #[cfg_attr(not(test), expect(dead_code, reason = "セルへのオーディオの録音 (plan_session_cell_recording §10 の 5) が使う"))]
    #[must_use]
    pub fn with(&self, id: AudioSourceId, cell: ClipKey, memory: Arc<TakeMemory>) -> Self {
        let mut next = self.clone();
        next.0.insert(id, Recording { cell, memory, seen: false });
        next
    }

    /// 録音を 1 つ外した表 (始まらずに終わった)。
    #[cfg_attr(not(test), expect(dead_code, reason = "セルへのオーディオの録音 (plan_session_cell_recording §10 の 5) が使う"))]
    #[must_use]
    pub fn without(&self, id: AudioSourceId) -> Self {
        let mut next = self.clone();
        next.0.remove(&id);
        next
    }

    /// 届いた `song` に合わせた表 (変わらなければ `None`)。セルが本物になった (列に入った) か、一度載った後で無くなった
    /// 録音を外す。本物になった録音のメモリは、その曲で組んだ描画の側が持ち続け、以後は decode 済みの素材と同じに扱われる。
    pub fn settled(&self, song: &Song) -> Option<Self> {
        if self.0.is_empty() {
            return None;
        }
        let scene_of = |cell: ClipKey| {
            let track = song.tracks.iter().find(|t| t.id == cell.track_id)?;
            track.session_clips.iter().find(|c| c.clip.id == cell.clip_id).map(|c| c.scene_id)
        };
        let mut next = self.clone();
        let mut changed = false;
        next.0.retain(|_, r| {
            let keep = match scene_of(r.cell) {
                // 列の無いセル = 録音中の仮のセル。
                Some(0) => {
                    changed |= !r.seen;
                    r.seen = true;
                    true
                }
                Some(_) => false,
                None => !r.seen,
            };
            changed |= !keep;
            keep
        });
        changed.then_some(next)
    }
}
