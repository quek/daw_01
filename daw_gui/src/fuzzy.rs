//! プラグインピッカー・フォントピッカーの検索。
//!
//! 打った文字が順序を保って飛び飛びにでも出ていれば残し ("murv" で "MTurboReverb")、**まとまって一致した
//! 候補ほど上**に並べる。飛び飛びの一致は長い名前なら大抵の語に当たる ("piano" が
//! "Graphic Equalizer x16 Mono" に当たる) ので、並べ替えないと目当てが埋もれる。

/// 一致の悪さ。小さいほど上に並べる。field の宣言順に比べる。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Cost {
    /// 一致した文字が何個の塊に分かれるか (そのまま含んでいれば 1)。
    runs: usize,
    /// 語の頭から始まらない塊の数。
    mid_word: usize,
    /// 塊と塊の間で飛ばした文字の数。
    skipped: usize,
    /// 何番目の field に当たったか (名前がメーカーより先)。
    field: usize,
    /// field の先頭から始まらない一致の数。
    inside: usize,
}

impl Cost {
    fn plus(self, o: Self) -> Self {
        Self {
            runs: self.runs + o.runs,
            mid_word: self.mid_word + o.mid_word,
            skipped: self.skipped + o.skipped,
            field: self.field + o.field,
            inside: self.inside + o.inside,
        }
    }
}

/// `items` のうち `query` に当たる物を、よく一致した順に返す。同じ良さなら `items` の並びのまま。
/// `fields` は候補 1 件の検索対象を、優先する順に並べたもの (名前、メーカー)。`query` が空白だけなら全件。
///
/// 空白で区切った語は、それぞれがどれかの field に当たればよい ("lsp comp")。
pub fn search<'a, T, const N: usize>(items: impl IntoIterator<Item = &'a T>, query: &str, fields: impl Fn(&T) -> [&str; N]) -> Vec<&'a T> {
    let words: Vec<Vec<char>> = query.split_whitespace().map(|w| w.chars().map(lower).collect()).collect();
    let mut hits: Vec<(Cost, &T)> = items
        .into_iter()
        .filter_map(|item| {
            let fields = fields(item);
            let total = words.iter().try_fold(Cost::default(), |total, word| {
                let best = fields.iter().enumerate().filter_map(|(field, text)| Some(Cost { field, ..match_cost(text, word)? })).min()?;
                Some(total.plus(best))
            })?;
            Some((total, item))
        })
        .collect();
    hits.sort_by_key(|(cost, _)| *cost);
    hits.into_iter().map(|(_, item)| item).collect()
}

/// `word` (小文字) の文字を順序どおりに `text` から拾う拾い方のうち、一番良いものの悪さ。拾えなければ `None`。
fn match_cost(text: &str, word: &[char]) -> Option<Cost> {
    // ほとんどの候補は、文字が順に出そろわない。
    let mut rest = text.chars().map(lower);
    if !word.iter().all(|want| rest.any(|c| c == *want)) {
        return None;
    }
    let text: Vec<char> = text.chars().collect();
    // ends[i] = いま見ている文字までの `word` を、最後の文字を text[i] に当てて拾ったときの一番良い悪さ。
    let mut ends: Vec<Option<Cost>> = Vec::new();
    for (n, &want) in word.iter().enumerate() {
        // 手前で終わった拾い方のうち、text[i] から新しい塊を始めるのに一番良いもの (`skipped` は i までの分を足してある)。
        let mut before = (n == 0).then(Cost::default);
        let mut next = vec![None; text.len()];
        for (i, &c) in text.iter().enumerate() {
            if lower(c) == want {
                let run = Cost {
                    runs: 1,
                    mid_word: usize::from(!starts_word(&text, i)),
                    inside: usize::from(n == 0 && i > 0),
                    ..Cost::default()
                };
                let new_run = before.map(|b| b.plus(run));
                let same_run = i.checked_sub(1).and_then(|prev| *ends.get(prev)?);
                next[i] = new_run.into_iter().chain(same_run).min();
            }
            if n > 0 {
                let skipped = before.map(|b| Cost { skipped: b.skipped + 1, ..b });
                before = skipped.into_iter().chain(ends[i]).min();
            }
        }
        ends = next;
    }
    ends.into_iter().flatten().min()
}

/// `text[i]` が語の頭か: 先頭、記号や空白の次、"MTurboReverb" の T と R のような大文字の切れ目。
fn starts_word(text: &[char], i: usize) -> bool {
    let Some(prev) = i.checked_sub(1).map(|p| text[p]) else {
        return true;
    };
    let next_is_lower = text.get(i + 1).is_some_and(|c| c.is_lowercase());
    !prev.is_alphanumeric() || (text[i].is_uppercase() && (!prev.is_uppercase() || next_is_lower))
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

#[cfg(test)]
mod tests {
    use super::search;

    fn names<'a>(items: &[(&'a str, &'a str)], query: &str) -> Vec<&'a str> {
        search(items, query, |i| [i.0, i.1]).into_iter().map(|i| i.0).collect()
    }

    #[test]
    fn matches_letters_in_order_ignoring_case() {
        for (name, query, expected) in [
            ("MTurboReverb", "murv", true),
            ("MTurboReverb", "MTURBO", true),
            ("MTurboReverb", "", true),
            ("MTurboReverb", "xyz", false),
            ("MTurboReverb", "mturboz", false),
            ("MTurboReverb", "vbr", false), // 順序が違う
            ("MTurboReverb", "bb", true),
            ("MTurboReverb", "bbb", false), // 同じ文字を 2 度使わない
            ("Pro-Q 3", "proq", true),
            ("Pro-Q 3", "q3", true),
        ] {
            assert_eq!(!names(&[(name, "")], query).is_empty(), expected, "{name:?} を {query:?} で");
        }
    }

    /// 各行の候補は、悪い順に渡しても良い順に並ぶ。
    #[test]
    fn better_matches_come_first() {
        for (query, best_first) in [
            // そのまま含む → 飛び飛び
            ("piano", &[("Piano (builtin)", "daw_01"), ("Graphic Equalizer x16 Mono", "LSP CLAP")][..]),
            // 語の頭 → 語の途中 → 飛び飛び
            ("eq", &[("Tone EQ", ""), ("Sequencer", ""), ("Expander Quad", "")]),
            // 塊の間が近い → 遠い
            ("proq", &[("Pro-Q 3", ""), ("Pro Graphic Q", "")]),
            // 名前の先頭 → 名前の途中 → メーカー
            ("surge", &[("Surge XT", ""), ("LSP Surge Filter", ""), ("Tuner", "Surge Synth Team")]),
            // 語ごとに名前とメーカーのどちらでもよく、どちらもまとまっている方が上
            ("lsp comp", &[("Compressor Mono", "LSP CLAP"), ("Clipper Oversampled Mono Expander", "LSP CLAP")]),
        ] {
            let worst_first: Vec<_> = best_first.iter().rev().copied().collect();
            let expected: Vec<_> = best_first.iter().map(|i| i.0).collect();
            assert_eq!(names(&worst_first, query), expected, "{query}");
        }
    }

    #[test]
    fn equal_matches_keep_their_order() {
        let items = [("Reverb", "daw_01"), ("Reverb B", "x"), ("Reverb A", "x")];
        assert_eq!(names(&items, "reverb"), ["Reverb", "Reverb B", "Reverb A"]);
        assert_eq!(names(&items, " "), ["Reverb", "Reverb B", "Reverb A"]);
    }
}
