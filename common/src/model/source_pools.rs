//! imported media source プール (audio / video / image) の採番・保存前 GC・load 時の
//! sentinel 解消と、GC と bundle 掃除が共有する到達可能性判定 ([`Song::live_source_ids`])。
//!
//! プールの型 ([`MediaPools`]) は `Song.media` として wire を渡るので model.rs に置き、ここは
//! wire に載らないロジックだけを持つ (`common/build.rs` の `WIRE_SOURCES` 対象外)。

use super::*;

/// [`Song::live_source_ids`] の戻り値: 到達可能な media source id。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LiveSourceIds {
    pub audio: std::collections::HashSet<AudioSourceId>,
    pub video: std::collections::HashSet<VideoSourceId>,
    pub image: std::collections::HashSet<ImageSourceId>,
}

/// media source 1 つ (どの pool の何番か)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SourceRef {
    Audio(AudioSourceId),
    Video(VideoSourceId),
    Image(ImageSourceId),
}

impl Song {
    /// 生きている content の event と、 track の口パク `mouth_map` から到達できる media source id
    /// ([`Song::for_each_source_use`] を集めたもの)。 [`Song::gc_source_pools`] (保存時の pool 整理)
    /// と `daw_gui::media_bundle` (保存時の bundle 掃除) が同じ判定を使う — ここが
    /// ずれると、 pool から落ちた source のファイルが「未参照」 としてゴミ箱へ行く。
    ///
    /// 到達可能性で数える (pool の存在ではなく) のは、 in-memory の pool は Undo 用に
    /// 参照ゼロの entry を保持し続けるため。
    pub fn live_source_ids(&self) -> LiveSourceIds {
        let mut live = LiveSourceIds::default();
        self.for_each_source_use(|_, source| {
            match source {
                SourceRef::Audio(id) => live.audio.insert(id),
                SourceRef::Video(id) => live.video.insert(id),
                SourceRef::Image(id) => live.image.insert(id),
            };
        });
        live
    }

    /// 使われている media source を、使っているトラックの id と一緒に 1 つずつ渡す (同じものが何度も来る)。
    /// 生きているクリップ ([`Song::for_each_live_clip`]) の event が指すものと、口パクの `mouth_map` (event を経由
    /// しない直接参照。未割当 = `0` は除く) の順。
    pub fn for_each_source_use(&self, mut f: impl FnMut(u32, SourceRef)) {
        self.for_each_live_clip(|track, content_id| self.for_each_content_source(content_id, |source| f(track, source)));
        for track in &self.tracks {
            if let Some(map) = &track.mouth_map {
                map.all_ids().filter(|id| *id != 0).for_each(|id| f(track.id, SourceRef::Image(id)));
            }
        }
    }

    /// content 1 つの event が指す media source (media を持たない content / 無い id は何も渡さない)。
    fn for_each_content_source(&self, content_id: ContentId, mut f: impl FnMut(SourceRef)) {
        match self.clip_contents.get(&content_id) {
            Some(ClipContent::Audio(a)) => a.events.iter().for_each(|ev| f(SourceRef::Audio(ev.source_id))),
            Some(ClipContent::Video(v)) => v.events.iter().for_each(|ev| f(SourceRef::Video(ev.source_id))),
            Some(ClipContent::Image(i)) => i.events.iter().for_each(|ev| f(SourceRef::Image(ev.source_id))),
            Some(ClipContent::Midi(_) | ClipContent::Automation(_) | ClipContent::Text(_)) | None => {}
        }
    }

    /// Allocate a fresh `AudioSourceId`, bumping the song-level counter.
    pub fn alloc_audio_source_id(&mut self) -> AudioSourceId {
        super::ids::take_next_id(&mut self.ids.next_audio_source_id)
    }

    /// v12 (`docs/plan_video.md` §2.4): allocate a fresh `VideoSourceId`.
    pub fn alloc_video_source_id(&mut self) -> VideoSourceId {
        super::ids::take_next_id(&mut self.ids.next_video_source_id)
    }

    /// v13 (`docs/plan_image_overlay.md` §2.4): allocate a fresh `ImageSourceId`.
    pub fn alloc_image_source_id(&mut self) -> ImageSourceId {
        super::ids::take_next_id(&mut self.ids.next_image_source_id)
    }

    /// 3 つの pool (audio / video / image) から、到達できない ([`Song::live_source_ids`]) entry を
    /// 落とす。保存前に clone へ掛けてファイル上の pool を整える (in-memory の pool は Undo 用に
    /// 参照ゼロの entry を持ち続ける)。image は `ImageEvent` に加えて track の `mouth_map`
    /// (口パク slot) も参照に数える — event に出ていない口形状の画像が save のたびに pool から落ち、
    /// 次回 load で mapping が空を指していた。
    pub fn gc_source_pools(&mut self) {
        let live = self.live_source_ids();
        self.media.audio_sources.retain(|id, _| live.audio.contains(id));
        self.media.video_sources.retain(|id, _| live.video.contains(id));
        self.media.image_sources.retain(|id, _| live.image.contains(id));
    }

    /// 3 つの pool で `0` sentinel の id に居る source を新しい id へ振り直し、各 counter を使用中の
    /// 最大 + 1 以上へ上げる (冪等。非 0 の id は触らない)。`ensure_clip_contents` と同じ規則。
    pub fn ensure_source_ids(&mut self) {
        let (media, ids) = (&mut self.media, &mut self.ids);
        ensure_pool_ids(&mut media.audio_sources, &mut ids.next_audio_source_id);
        ensure_pool_ids(&mut media.video_sources, &mut ids.next_video_source_id);
        ensure_pool_ids(&mut media.image_sources, &mut ids.next_image_source_id);
    }
}

/// [`Song::ensure_source_ids`] の 1 pool 分。`0` を指す event は付け替えない — 未解決の import は
/// 「source が見つからない」と出すのが正しい。新しい source は必ず `alloc_*_source_id` で採番し
/// sentinel `0` を避けること。
fn ensure_pool_ids<T>(pool: &mut HashMap<u32, T>, next: &mut u32) {
    let max_seen = pool.keys().copied().max().unwrap_or(0);
    *next = (*next).max(max_seen + 1);
    if let Some(orphan) = pool.remove(&0) {
        let id = super::ids::take_next_id(next);
        pool.insert(id, orphan);
    }
}
