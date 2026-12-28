//! Arranger セクション帯の破壊的編集 (移動 / 複製 / 削除)。帯の中身ごと時間を動かすのは [`Song::ripple`] 1 本。
//!
//! 型 ([`Section`]) は wire を渡るので `sections.rs` に置き、ここは wire に載らないロジック
//! だけを持つ (`common/build.rs` の `WIRE_SOURCES` 対象外)。

use super::*;

/// セクション帯を `desired_start` (= ドラッグ中に画面で見えている、動かした後の開始拍) へ動かすとき、実際に着地する開始拍
/// (r.md #71)。帯を抜いて詰めた後の並びで決める。
///
/// 表示 (widget の ghost) と確定 ([`Song::move_section`]) が共有するので、見えていた位置に落ちる。2 度通しても変わらない。
/// `others` は動かす帯を除いた、いまの帯の `(start_beat, len_beats)`。
#[must_use]
pub fn resolve_section_move_dest<I>(
    others: I,
    moved_start: f64,
    moved_len: f64,
    desired_start: f64,
) -> f64
where
    I: IntoIterator<Item = (f64, f64)>,
{
    let lifted = Ripple::Delete { a: moved_start, b: moved_start + moved_len };
    resolve_section_drop_start(others.into_iter().map(|(start, len)| (lifted.position(start), len)), desired_start)
}

/// 帯を `desired_start` へ落とすとき、実際に着地する開始拍 (r.md #71)。`existing` の帯 (`(start_beat, len_beats)`) に食い込む
/// 位置なら近い方の境へ寄せ (Studio One の insert-before / replace 相当)、そうでなければそのまま。
///
/// 落とし先から後ろは右へ逃げるので、重なりうるのは落とし先より手前から始まる帯だけ。帯どうしは重ならないので、食い込む
/// 相手は多くて 1 つ。
///
/// 参考: Studio One の Arranger Track は、落とし先の帯を「置き換える / 前後に挿入する」のどれになるかをポインタの位置で決め、
/// タグで予告する (<https://www.soundonsound.com/techniques/studio-one-making-arrangements>)。
#[must_use]
pub fn resolve_section_drop_start<I>(existing: I, desired_start: f64) -> f64
where
    I: IntoIterator<Item = (f64, f64)>,
{
    let dest = desired_start.max(0.0);
    for (start, len) in existing {
        if start < dest && start + len > dest {
            let (lo, hi) = (start, start + len);
            return if dest - lo <= hi - dest { lo } else { hi };
        }
    }
    dest
}

impl Song {
    /// `sections` の invariant を回復する: `start_beat` 昇順、互いに非交差
    /// (重複なし、隙間は許容)、`len_beats > 0`。セクションを追加 / 移動 / リサイズした
    /// あとに呼ぶ。重複は「先に始まる方を優先」 (= 後発の `start_beat` を直前 section の
    /// `end_beat` までクランプして隙間化) して解消し、長さが `0` 以下になった section は
    /// 破棄する。idempotent。
    pub fn normalize_sections(&mut self) {
        self.sections.sort_by(|a, b| {
            a.start_beat
                .partial_cmp(&b.start_beat)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut prev_end = f64::NEG_INFINITY;
        for s in &mut self.sections {
            if s.start_beat < prev_end {
                let end = s.end_beat();
                s.start_beat = prev_end;
                s.len_beats = (end - prev_end).max(0.0);
            }
            prev_end = s.end_beat();
        }
        self.sections.retain(|s| s.len_beats > BEAT_EPS);
    }

    /// 読み込みの信頼境界: 時間を動かす操作は帯の両端をそのまま使うので、使えない拍の帯を直すか捨ててから
    /// [`Self::normalize_sections`] を通す。
    pub(super) fn sanitize_sections(&mut self) {
        self.sections.retain(|s| s.start_beat.is_finite() && s.len_beats.is_finite());
        for s in self.sections.iter_mut().filter(|s| s.start_beat < 0.0) {
            s.len_beats += s.start_beat;
            s.start_beat = 0.0;
        }
        self.normalize_sections();
    }

    /// セクション帯を、中身ごと `dest_start` へ動かして曲構成を組み替える (Studio One 流の能動アレンジャー)。通り過ぎた
    /// 区間は帯の長さだけ逆向きに寄る。帯の両端と落とし先をまたぐものは割れて、前後へ分かれる (Studio One の
    /// split-at-boundary)。着地する拍は [`resolve_section_move_dest`]。動かなければ `None`。
    pub fn move_section(&mut self, section_id: u32, dest_start: f64) -> Option<Ripple> {
        let (a, b) = self.section_span(section_id)?;
        let others = self.sections.iter().filter(|s| s.id != section_id).map(|s| (s.start_beat, s.len_beats));
        let to = resolve_section_move_dest(others, a, b - a, dest_start);
        // 元の位置へ寄せ戻されただけなら、何も割らない (undo も `*` も付けない)。
        if same_beat(a, to) {
            return None;
        }
        let r = if to > a { Ripple::Swap { a, m: b, b: to + (b - a) } } else { Ripple::Swap { a: to, m: a, b } };
        Some(self.ripple(r, |_| ()))
    }

    /// セクション帯を、中身ごと `dest_start` へ複製して差し込む (元は残す。中身は共有 = REAPER の pooled)。他の帯に
    /// 食い込む位置なら [`resolve_section_drop_start`] が寄せる。複製しなければ `None`。
    pub fn duplicate_section(&mut self, section_id: u32, dest_start: f64) -> Option<Ripple> {
        let (a, b) = self.section_span(section_id)?;
        let at = resolve_section_drop_start(self.sections.iter().map(|s| (s.start_beat, s.len_beats)), dest_start);
        self.duplicate_range_to(a, b, at)
    }

    /// セクション帯だけ削除する (内容は温存、 Studio One の Backspace 相当)。
    /// 削除できたら `true`。
    pub fn delete_section(&mut self, section_id: u32) -> bool {
        let before = self.sections.len();
        self.sections.retain(|s| s.id != section_id);
        self.sections.len() != before
    }

    /// セクションの**時間範囲ごと**削除して詰める (Studio One の "Delete Range" 相当、破壊的)。`None` = 何もしなかった。
    pub fn delete_section_range(&mut self, section_id: u32) -> Option<Ripple> {
        let (a, b) = self.section_span(section_id)?;
        self.delete_time_range(a, b)
    }

    /// 帯の `(開始拍, 終わりの拍)`。
    #[must_use]
    pub fn section_span(&self, id: u32) -> Option<(f64, f64)> {
        self.sections.iter().find(|s| s.id == id).map(|s| (s.start_beat, s.end_beat()))
    }
}
