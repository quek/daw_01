//! 「content への窓」を持つクリップの共通操作 — **窓を詰める規則と、非重なり不変条件の唯一の実装**。
//!
//! アレンジのクリップ (`Clip`) とオートメーションクリップ (`AutomationClip`) は
//! `start_beat` / `length_beats` / `content_offset_beats` / `id` という同じ窓を持つ。
//! 上書き規則 (`docs/plan_range_selection.md` §6.2) と、窓の一部だけを見せる片の作り方
//! ([`ClipWindow::piece`]: 分割 / 範囲のコピー / 時間のコピー) を経路ごとに書くと片方だけ直って
//! 静かに食い違うので、ここ 1 本に集約する。

use super::{BEAT_EPS, at_or_after, moved_by, spans_overlap};

/// content への窓を持つクリップ。
pub trait ClipWindow: Clone {
    fn window_id(&self) -> u32;
    fn set_window_id(&mut self, id: u32);
    fn window_start(&self) -> f64;
    fn set_window_start(&mut self, v: f64);
    fn window_len(&self) -> f64;
    fn set_window_len(&mut self, v: f64);
    fn window_offset(&self) -> f64;
    fn set_window_offset(&mut self, v: f64);
    fn window_end(&self) -> f64 {
        self.window_start() + self.window_len()
    }
    /// 窓の先頭を `head` 拍・末尾を `tail` 拍削る (`0` = その端はそのまま) ときの、**端に付くもの**の作り直し。
    /// 窓そのものはまだ動かしていない状態で呼ばれる ([`Self::trim_to`])。
    ///
    /// - 窓の外へ鳴らす張り出し (クロスフェード) は組んだ相手との境界のための量なので、新しい端は継がない。
    ///   継ぐと、その端に接するもの (分割した同じ content の続き / 上書きで置いたクリップ) の上で窓の外の素材が
    ///   重なって鳴る (掛けた印は、掛けた境界の端だけのもの)。
    /// - 端の fade (字幕、[`super::Clip::fade`]) は、切り口を跨ぐランプの続きだけが残る。
    ///
    /// 端に付くものを持たない窓 (オートメーション) は何もしない。
    fn cut_edges(&mut self, _head: f64, _tail: f64) {}

    /// 外から来た窓を使える値にする ([`sanitized_window`])。端に付くもの ([`Self::sanitize_edges`]) は値域へ。
    /// `false` なら捨てる。
    fn sanitize(&mut self) -> bool {
        let Some((start, offset)) = sanitized_window(self.window_start(), self.window_len(), self.window_offset()) else {
            return false;
        };
        self.set_window_start(start);
        self.set_window_offset(offset);
        self.sanitize_edges();
        true
    }

    /// 端に付くもの ([`Self::cut_edges`]) の値域を正す。
    fn sanitize_edges(&mut self) {}

    /// 前の片の続きにする ([`super::Clip::continuation`])。
    fn mark_continuation(&mut self) {}

    /// 窓を song 拍 `[start, end)` (いまの窓の内側) へ詰める。**content には触らない** — 見せている中身は曲の上の
    /// 同じ位置に留まる。端ちょうど ([`BEAT_EPS`] 以内) は元の値のまま使い、浮動小数の往復で窓の端を 1 ulp もずらさない。
    fn trim_to(&mut self, start: f64, end: f64) {
        let (s0, e0) = (self.window_start(), self.window_end());
        let (head, tail) = (moved_by(s0, start), moved_by(end, e0));
        if head == 0.0 && tail == 0.0 {
            return;
        }
        self.cut_edges(head, tail);
        let new_start = if head == 0.0 { s0 } else { start };
        self.set_window_offset(self.window_offset() + head);
        self.set_window_start(new_start);
        self.set_window_len(if tail == 0.0 { e0 } else { end } - new_start);
    }

    /// 窓の一部 `[start, end)` だけを見せる片 (元はそのまま)。頭を切った片は前の片の続きになる
    /// ([`Self::mark_continuation`])。窓と重ならなければ `None`。
    #[must_use]
    fn piece(&self, start: f64, end: f64) -> Option<Self> {
        let (s0, e0) = (self.window_start(), self.window_end());
        let (a, b) = (start.max(s0), end.min(e0));
        if at_or_after(a, b) {
            return None;
        }
        let mut piece = self.clone();
        piece.trim_to(a, b);
        if !at_or_after(s0, a) {
            piece.mark_continuation();
        }
        Some(piece)
    }
}

/// 外から来た窓 (クリップボード) の、使える (開始, ずれ)。非有限は 0 (ずれは負も正当: 左端を外へ伸ばしたクリップ)。
/// 長さが正でなければ `None` (= 捨てる)。
#[must_use]
pub fn sanitized_window(start: f64, len: f64, offset: f64) -> Option<(f64, f64)> {
    let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
    (len.is_finite() && len > 0.0).then(|| (finite(start), finite(offset)))
}

/// 窓の左端から `local` 拍の所が、長さ `len` の窓の中か (両端ちょうども中)。
#[must_use]
pub fn window_shows(local: f64, len: f64) -> bool {
    /// 拍の足し引きの丸めで、端の点が外に見えないように。
    const SLACK: f64 = 1e-6;
    (-SLACK..=len + SLACK).contains(&local)
}

/// `[start, end)` に掛かるクリップを**上書き規則**で削り取る。
///
/// | 状況 | 結果 |
/// |---|---|
/// | 完全に覆われる | 削除 |
/// | 端が食い込まれる | その分だけ縮む (trim) |
/// | 真ん中を覆われる | 2 つに分割され、覆われた部分が消える |
///
/// trim / 分割は **content を一切触らない** — 窓だけを動かす。 分割後の 2 断片は
/// 同じ content を共有した 2 つの窓になるので、linked clip の関係も壊れない (字幕の右断片だけは、呼び側の
/// [`super::Song::carve_clip_range`] / [`super::Song::place_clip`] が後から自分の中身を持たせる)。
///
/// `except_id` はその id を対象から外す (自分自身を削らないため)。
/// `alloc_id` は分割で生じる右断片に振る新しい id を返す。
/// 返り値は 1 つでも変更したか。
pub fn carve_range<T: ClipWindow>(
    clips: &mut Vec<T>,
    start: f64,
    end: f64,
    except_id: Option<u32>,
    mut alloc_id: impl FnMut() -> u32,
) -> bool {
    if at_or_after(start, end) {
        return false;
    }
    let mut changed = false;
    let mut split_right: Vec<T> = Vec::new();
    clips.retain_mut(|c| {
        if Some(c.window_id()) == except_id {
            return true;
        }
        let (c0, c1) = (c.window_start(), c.window_end());
        if !spans_overlap((c0, c1), (start, end)) {
            return true;
        }
        changed = true;
        let keep_left = !at_or_after(c0, start);
        let keep_right = !at_or_after(end, c1);
        match (keep_left, keep_right) {
            (false, false) => false, // 完全被覆
            (true, false) => {
                c.trim_to(c0, start); // 右側を削る
                true
            }
            (false, true) => {
                // 左側を削る。頭が隠れても前の片が残っていないので、続きの片にはしない (字幕は新しい頭から読む)。
                c.trim_to(end, c1);
                true
            }
            (true, true) => {
                // 真ん中を抜く。 自分は左断片になり、右断片 (= 続きの片) を後で足す。
                split_right.extend(c.piece(end, c1));
                c.trim_to(c0, start);
                true
            }
        }
    });
    for mut right in split_right {
        let id = alloc_id();
        right.set_window_id(id);
        clips.push(right);
    }
    changed
}

/// 実在 id と衝突しない次の clip id。`counter` が `clips` (アレンジとセルの両方) より遅れていても安全。
pub(super) fn next_free_clip_id<'a, T: ClipWindow + 'a>(counter: u32, clips: impl Iterator<Item = &'a T>) -> u32 {
    let max_used = clips.map(ClipWindow::window_id).max().unwrap_or(0);
    counter.max(1).max(max_used.saturating_add(1))
}

/// 既存の重なりを解消する (読み込み時の移行)。
///
/// **配列順で後ろにあるもの (= 描画で前面に来ているもの) が勝つ。**
/// **冪等** — 2 回目以降は重なりが無いので `false` を返す。
pub fn resolve_overlaps<T: ClipWindow>(
    clips: &mut Vec<T>,
    mut alloc_id: impl FnMut() -> u32,
) -> bool {
    let mut changed = false;
    let src = std::mem::take(clips);
    for clip in src {
        if clip.window_len() <= BEAT_EPS {
            changed = true;
            continue;
        }
        changed |= carve_range(clips, clip.window_start(), clip.window_end(), None, &mut alloc_id);
        clips.push(clip);
    }
    changed
}
