//! M14 Phase 58: text_input の cursor / selection x 位置を **glyphon と同じレイアウト** で
//! pixel-accurate に計算するための shape ユーティリティ。
//!
//! `FontSystem` は **所有せず、呼び出し側 (通常は renderer 所有のもの) が注入する**
//! (arch-refactor S4d: measure と raster が同一 FontSystem = 同一 font DB / shape 設定を
//! 共有する SSoT。ui 側で別 FontSystem を二重ロードしない)。scratch buffer だけは
//! 初回 measure 時に注入 FontSystem で lazy 生成して使い回す。
//!
//! `Ui::measure_text(&str, font_size)` の 1 fn 経由で呼ばれる。`approx_text_width`
//! (ASCII 7px / CJK 14px の固定概算) は proportional font で実 advance とのずれが
//! 大きく ("m" は ~11px、"i" は ~4px)、長い text で 40-50px 単位の cursor ずれが出ていた。

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping};
use daw_ui_renderer::DEFAULT_FONT_FAMILY;
use unicode_segmentation::UnicodeSegmentation;
// `Align` は `Buffer::set_text` の 5 番目引数 (cosmic-text 0.18 から導入)。
// 1 行 measure では align 不要なので `None` を渡す。

/// 測った幅の cache の 1 件。
#[derive(Debug, Clone, Copy)]
struct Measured {
    advance: f32,
    /// 最後に引いた (または測った) フレーム ([`TextMetrics::end_frame`] が数える)。
    last_seen: u64,
}

/// 何フレーム引かれなかった entry を捨てるか (renderer の `GlyphPipeline` と同じ方式)。
const EVICT_AFTER_FRAMES: u64 = 300;

/// text shape による 1 行テキストの advance 計算器。`UiHost` が 1 つ持つ。
///
/// FontSystem は保持せず measure ごとに `&mut FontSystem` を受ける。`measure_advance` は
/// 0 以上の f32 を返す (空文字列なら 0.0)。
///
/// 測った幅は `(font_size, text)` で cache する。cosmic-text の `Buffer::set_text` は同じ文字列でも毎回
/// 行を作り直してフル shaping する (shape-run-cache は既定で無効) ので、即時モードで毎フレーム同じラベルを
/// 測ると、そのたびに shaping が走っていた。幅は `(text, font_size, FontSystem の font DB)` だけで決まる純関数で、
/// 書体は [`DEFAULT_FONT_FAMILY`] 固定・実行中に font DB を変える呼び出しも無いので、cache は正確。引くときは
/// 確保しない (`&str` のまま引く。確保は初めて測る文字列だけ)。大きさは [`Self::end_frame`] が
/// [`EVICT_AFTER_FRAMES`] 使われなかったものを捨てて抑える (頭打ちは「直近の
/// フレームで測った種類の数」)。
pub struct TextMetrics {
    /// re-use する scratch buffer (毎呼び出しで `set_text` し直す)。注入 FontSystem で
    /// 初回に lazy 生成する (FontSystem を所有しないため construct 時には作れない)。
    scratch: Option<Buffer>,
    /// 省略記号文字列。 描画フォントで `…` (U+2026) が実字形を持てば `"…"`、
    /// 無ければ ASCII `"..."`。 初回 [`Self::ellipsis`] 呼び出し時に shape して 1 度だけ確定。
    ellipsis: Option<&'static str>,
    /// 測った幅: `font_size.to_bits()` → 文字列 → 幅。
    measured: std::collections::HashMap<u32, std::collections::HashMap<Box<str>, Measured>>,
    /// [`Self::end_frame`] を呼んだ回数 (= 今のフレームの番号)。
    frame: u64,
}

impl Default for TextMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for TextMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextMetrics").finish_non_exhaustive()
    }
}

impl TextMetrics {
    #[must_use]
    pub fn new() -> Self {
        Self { scratch: None, ellipsis: None, measured: std::collections::HashMap::new(), frame: 0 }
    }

    /// フレームの末尾 (`UiHost` が scenegraph の掃除と並べて呼ぶ): [`EVICT_AFTER_FRAMES`] 引かれなかった幅を捨てる。
    pub fn end_frame(&mut self) {
        let frame = self.frame;
        for by_text in self.measured.values_mut() {
            by_text.retain(|_, m| frame.saturating_sub(m.last_seen) < EVICT_AFTER_FRAMES);
        }
        self.measured.retain(|_, by_text| !by_text.is_empty());
        self.frame = frame.wrapping_add(1);
    }

    /// cache に持っている幅の数 (テスト用)。
    #[cfg(test)]
    fn cached_len(&self) -> usize {
        self.measured.values().map(std::collections::HashMap::len).sum()
    }

    /// 注入された `FontSystem` で scratch buffer を lazy 生成し `&mut` を返す。
    fn scratch_mut(&mut self, font_system: &mut FontSystem) -> &mut Buffer {
        if self.scratch.is_none() {
            // metrics は measure ごとに上書きするので仮の小さい値で初期化。
            self.scratch = Some(Buffer::new(font_system, Metrics::new(14.0, 16.8)));
        }
        self.scratch.as_mut().expect("just inserted")
    }

    /// 省略記号として描画する文字列を返す。 描画フォント (`DEFAULT_FONT_FAMILY` +
    /// cosmic-text の font fallback) で `…` (U+2026) が実字形 (= `.notdef` 以外) に
    /// shape できれば `"…"`、 できなければ豆腐 (□) を避けて ASCII `"..."` を返す。
    /// renderer 側 `GlyphPipeline` と同じ family / shaping で判定するので、 ここで
    /// 実字形と判定したものは実描画でも豆腐にならない (Single Source of Truth)。
    /// 結果は初回に 1 度だけ確定して cache する。
    pub fn ellipsis(&mut self, font_system: &mut FontSystem) -> &'static str {
        if let Some(e) = self.ellipsis {
            return e;
        }
        let resolved = if self.shapes_to_real_glyphs(font_system, "…") { "…" } else { "..." };
        self.ellipsis = Some(resolved);
        resolved
    }

    /// `text` を描画フォントで shape し、 並んだ全 glyph が `.notdef` (glyph_id 0 = 豆腐)
    /// 以外なら `true`。 空文字列は `false`。 `measure_advance` と同じ scratch / attrs を
    /// 使うので、 ここで `true` の文字列は実描画でも同じ glyph に解決される。
    fn shapes_to_real_glyphs(&mut self, font_system: &mut FontSystem, text: &str) -> bool {
        let metrics = Metrics::new(14.0, 16.8);
        let scratch = self.scratch_mut(font_system);
        scratch.set_metrics(font_system, metrics);
        scratch.set_size(font_system, None, Some(16.8));
        let attrs = Attrs::new().family(Family::Name(DEFAULT_FONT_FAMILY));
        scratch.set_text(font_system, text, &attrs, Shaping::Advanced, None);
        scratch.shape_until_scroll(font_system, false);
        let mut any = false;
        for run in scratch.layout_runs() {
            for glyph in run.glyphs {
                any = true;
                // glyph_id 0 は OpenType/TrueType 仕様で常に `.notdef` (豆腐)。
                // cosmic-text は HackGen に無ければ fallback font を試すので、 0 が残るのは
                // システム上どのフォントにも字形が無い真の豆腐ケースだけ。
                if glyph.glyph_id == 0 {
                    return false;
                }
            }
        }
        any
    }

    /// `text` を `font_size` で shape し、最初の line の **末尾までの x advance** を返す。
    /// 空文字列なら 0.0。
    ///
    /// line_height は advance 計算に影響しないが、cosmic-text の API 上必要。font_size の
    /// 1.2 倍を使う (ui 内で固定の慣用値)。同じ `(font_size, text)` は cache から返す (型の doc)。
    pub fn measure_advance(&mut self, font_system: &mut FontSystem, text: &str, font_size: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let frame = self.frame;
        if let Some(m) = self.measured.get_mut(&font_size.to_bits()).and_then(|by_text| by_text.get_mut(text)) {
            m.last_seen = frame;
            return m.advance;
        }
        let advance = self.shape_advance(font_system, text, font_size);
        self.measured.entry(font_size.to_bits()).or_default().insert(text.into(), Measured { advance, last_seen: frame });
        advance
    }

    /// `text` を shape して幅を測る (cache を通らない)。
    fn shape_advance(&mut self, font_system: &mut FontSystem, text: &str, font_size: f32) -> f32 {
        // layout_runs は実 layout 済みの runs (= 各 line)。1 行を想定して max line.w を取る。
        self.shape(font_system, text, font_size, Some(font_size * 1.2))
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0_f32, f32::max)
    }

    /// カーソルを置ける場所 (書記素の境目) を `(byte 位置, x)` で、byte 順に全部返す。shape は 1 回。
    ///
    /// 先頭 (0) と末尾 (`text.len()`) を必ず含む。x は描画と同じ並びから取る。合字は中の字数で等分し、
    /// 右から左へ書く字は右端を始まりとする。改行を含む文は行ごとに x が 0 へ戻る (描画と同じ)。
    pub(crate) fn caret_stops(&mut self, font_system: &mut FontSystem, text: &str, font_size: f32) -> Vec<(usize, f32)> {
        let buffer = self.shape(font_system, text, font_size, None);
        let mut line_starts = Vec::with_capacity(buffer.lines.len());
        let mut next = 0;
        for line in &buffer.lines {
            line_starts.push(next);
            next += line.text().len() + line.ending().as_str().len();
        }
        let mut stops = Vec::with_capacity(text.len() + 1);
        for run in buffer.layout_runs() {
            // 1 つの字が複数の glyph になることがある (byte 範囲が同じ)。字ごとに左右の端をまとめる。
            let mut clusters: Vec<Cluster> = Vec::with_capacity(run.glyphs.len());
            for g in run.glyphs {
                let (left, right) = (g.x, g.x + g.w);
                match clusters.last_mut() {
                    Some(c) if c.start == g.start => (c.left, c.right) = (c.left.min(left), c.right.max(right)),
                    _ => clusters.push(Cluster { start: g.start, end: g.end, left, right, rtl: g.level.is_rtl() }),
                }
            }
            clusters.sort_by_key(|c| c.start);
            let base = line_starts[run.line_i];
            let mut end_x = 0.0;
            for c in clusters {
                let (from, to) = if c.rtl { (c.right, c.left) } else { (c.left, c.right) };
                let part = &run.text[c.start..c.end];
                let n = part.graphemes(true).count().max(1) as f32;
                stops.extend(
                    part.grapheme_indices(true).enumerate().map(|(k, (i, _))| (base + c.start + i, from + (to - from) * k as f32 / n)),
                );
                end_x = to;
            }
            stops.push((base + run.text.len(), end_x));
        }
        stops.push((text.len(), stops.last().map_or(0.0, |s| s.1)));
        stops.dedup_by_key(|s| s.0);
        stops
    }

    /// scratch buffer に `text` を並べる。
    fn shape(&mut self, font_system: &mut FontSystem, text: &str, font_size: f32, height: Option<f32>) -> &Buffer {
        let metrics = Metrics::new(font_size, font_size * 1.2);
        let scratch = self.scratch_mut(font_system);
        scratch.set_metrics(font_system, metrics);
        // width=None で wrap せず 1 行で並べさせる。glyphon の draw 側でも `set_size(None, ..)`
        // を使う設定。
        scratch.set_size(font_system, None, height);
        // renderer 側 GlyphPipeline と同じ family / shaping で shape する (Single Source of Truth)。
        let attrs = Attrs::new().family(Family::Name(DEFAULT_FONT_FAMILY));
        scratch.set_text(
            font_system,
            text,
            &attrs,
            Shaping::Advanced,
            None, // Align: 1 行 measure には不要
        );
        scratch.shape_until_scroll(font_system, false);
        scratch
    }
}

/// 並べた後の 1 字 (行の中の byte 範囲と、左右の端の x)。
struct Cluster {
    start: usize,
    end: usize,
    left: f32,
    right: f32,
    rtl: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_returns_zero() {
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        assert!(m.measure_advance(&mut fs, "", 14.0).abs() < f32::EPSILON);
    }

    #[test]
    fn longer_text_yields_wider_advance() {
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        let short = m.measure_advance(&mut fs, "a", 14.0);
        let long = m.measure_advance(&mut fs, "aaaaaaaaaa", 14.0);
        assert!(long > short, "10 chars should be wider than 1: short={short} long={long}");
        // proportional font の実 advance は 0 ではないはず
        assert!(short > 0.0);
    }

    /// 境目の x は、そこまでの部分文字列を測った幅と一致する (カーソルが字の間に立つ)。両端を必ず含む。
    #[test]
    fn caret_stops_match_measured_prefixes() {
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        for text in ["", "abc あいう 漢字", "か\u{3099}き", "one\ntwo", "tail\n"] {
            let stops = m.caret_stops(&mut fs, text, 14.0);
            let bytes: Vec<usize> = stops.iter().map(|s| s.0).collect();
            let mut want: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| i).collect();
            want.push(text.len());
            assert_eq!(bytes, want, "{text:?}");
            for (at, x) in stops.into_iter().filter(|_| !text.contains('\n')) {
                let prefix = m.measure_advance(&mut fs, &text[..at], 14.0);
                assert!((x - prefix).abs() < 0.1, "{text:?} の {at}: {x} / {prefix}");
            }
        }
    }

    /// 右から左へ書く字は、始まりが右端・終わりが左端になる。
    #[test]
    fn caret_stops_of_right_to_left_text_run_from_the_right_edge() {
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        let stops = m.caret_stops(&mut fs, "\u{5e9}\u{5dc}\u{5d5}\u{5dd}", 14.0);
        assert_eq!(stops.len(), 5);
        assert!(stops.windows(2).all(|w| w[0].1 > w[1].1), "{stops:?}");
    }

    #[test]
    fn larger_font_size_yields_wider_advance() {
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        let small = m.measure_advance(&mut fs, "hello", 10.0);
        let big = m.measure_advance(&mut fs, "hello", 28.0);
        // 同じ text なら font_size 大の方が advance も大きい (font 種別に依存しない普遍テスト)。
        assert!(big > small, "size 28 should be wider than 10: small={small} big={big}");
    }

    /// 同じ `(font_size, text)` は cache から同じ幅を返し (大きさが違えば別に測る)、しばらく測られなかった幅は
    /// `end_frame` で捨てる (測り直しても同じ幅)。
    #[test]
    fn measured_widths_are_cached_per_size_and_evicted_when_unused() {
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        let a = m.measure_advance(&mut fs, "Rack", 12.0);
        assert_eq!(m.measure_advance(&mut fs, "Rack", 12.0), a, "2 回目は cache の同じ値");
        assert_eq!(m.cached_len(), 1);
        let big = m.measure_advance(&mut fs, "Rack", 24.0);
        assert!(big > a, "大きさが違えば別に測る: {a} / {big}");
        assert_eq!(m.cached_len(), 2);
        // 12px だけ毎フレーム測り続け、24px は測らない → 24px だけが捨てられる。
        for i in 0..=EVICT_AFTER_FRAMES {
            assert_eq!(m.cached_len(), 2, "{i} フレームまでは残る");
            m.measure_advance(&mut fs, "Rack", 12.0);
            m.end_frame();
        }
        assert_eq!(m.cached_len(), 1, "使われなかった幅は捨てる");
        assert_eq!(m.measure_advance(&mut fs, "Rack", 24.0), big, "測り直しても同じ幅");
    }

    #[test]
    fn ellipsis_resolves_to_renderable_string() {
        // daw_01 #079: ellipsis は実字形を持つ文字列を返す ("…" か fallback "...")、
        // どちらでも measure > 0 で豆腐ではない。 同じ結果を cache する。
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        let e = m.ellipsis(&mut fs);
        assert!(e == "…" || e == "...", "ellipsis は '…' か '...': got {e:?}");
        assert!(m.measure_advance(&mut fs, e, 14.0) > 0.0, "ellipsis は実幅を持つ");
        assert_eq!(m.ellipsis(&mut fs), e, "2 回目も同じ結果 (cache)");
    }

    #[test]
    fn ascii_text_shapes_to_real_glyphs() {
        // sanity: 通常の ASCII は .notdef にならない (= 検出ロジックが真陽性を返す)。
        let mut fs = daw_ui_renderer::fonts::new_font_system();
        let mut m = TextMetrics::new();
        assert!(m.shapes_to_real_glyphs(&mut fs, "abc"));
        assert!(!m.shapes_to_real_glyphs(&mut fs, ""), "空文字列は実字形なし");
    }
}
