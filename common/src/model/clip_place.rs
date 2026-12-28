//! アレンジのトラックへクリップを**置く / 範囲を削る唯一の口**。
//!
//! 上書き規則の実装は [`super::carve_range`] 1 本で、ここはその後始末 — 真ん中を抜かれて割れた字幕に自分の中身を
//! 持たせる ([`Song::give_pieces_own_text`]) — までを済ませる。 後始末は曲の content の表が要るので、[`Track`] だけを
//! 触る同じ名前の関数は model の外へ出さない。

use super::{Clip, ClipKey, Song};

impl Song {
    /// トラック `track_id` のアレンジにクリップを置く。
    ///
    /// `clip` の占有区間に掛かる既存クリップを上書き規則で削り取ってから置く (`Track::clips` の非重なり不変条件)。
    /// 同じ id のクリップが既に居れば取り除いてから置き直すので、「このクリップをここへ動かす」にもそのまま使える
    /// (冪等)。 `id == 0` なら採番する。 返り値は確定した `Clip::id` (トラックが無ければ `None`)。
    pub fn place_clip(&mut self, track_id: u32, clip: Clip) -> Option<u32> {
        let (id, pieces) = self.track_by_id_mut(track_id)?.place_clip(clip);
        self.give_pieces_own_text(track_id, &pieces);
        Some(id)
    }

    /// トラック `track_id` の `[start, end)` に掛かるクリップを**上書き規則**で削り取る ([`super::carve_range`])。
    /// `except_clip_id` はその id のクリップを対象から外す (自分自身を削らないため)。
    pub fn carve_clip_range(&mut self, track_id: u32, start: f64, end: f64, except_clip_id: Option<u32>) {
        let Some(track) = self.track_by_id_mut(track_id) else {
            return;
        };
        let pieces = track.carve_clip_range(start, end, except_clip_id);
        self.give_pieces_own_text(track_id, &pieces);
    }

    /// 1 つのクリップを割ってできた**後ろの片** `pieces` のうち、字幕に自分の中身を持たせる。
    ///
    /// ほかの content は、片が同じ中身を別の窓で見るので共有したままでよい (窓の外に隠れていた素材も失われない)。 字幕は
    /// 中身が 1 つの文なので、共有したままだと片方の文を変えたときに反対側の片まで変わる。 先頭の片は元の中身のまま
    /// なので、リンクは切れない。
    pub(super) fn give_pieces_own_text(&mut self, track_id: u32, pieces: &[u32]) {
        for &clip_id in pieces {
            let key = ClipKey { track_id, clip_id };
            let content = self.clip_by_key(key).and_then(|c| self.clip_contents.get(&c.content_id));
            if content.is_some_and(|c| c.text().is_some()) {
                self.unshare_clip(key);
            }
        }
    }
}
