//! 歌詞の本文の 1 行を書き換える計算 (`docs/plan_lyric_strip.md` §6)。ピアノロールの歌詞の帯と歌詞タブが同じものを使う。
//!
//! 行は番号でなく本文の中の位置で指す: [`crate::lyric_text::align`] の行番号は空行と記号だけの行を飛ばすので、番号のままだと別の行を
//! 書き換える。

use std::ops::Range;

use crate::lyric_text::{LyricUnit, UnitKind, parse};

/// 本文の中の、書く行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinePlace {
    /// この位置 (byte) にある行。
    Line(usize),
    /// まだ無い行。この位置から始まる行の手前に入る (本文の長さなら、終わりに足す。それより先なら、終わりの空の行を埋めずに、その
    /// 下に足す)。
    New(usize),
}

/// 書き換えた後の本文と、続けて打つ所。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEdit {
    pub text: String,
    pub open: LinePlace,
    /// 開く行の中のカーソル (byte)。
    pub caret: usize,
}

/// 位置 `at` にある行の範囲 (改行を含まない)。
#[must_use]
pub fn line_at(text: &str, at: usize) -> Range<usize> {
    let at = text.floor_char_boundary(at);
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    start..end
}

/// 今 `place` に書いてある字。
#[must_use]
pub fn line_text(text: &str, place: LinePlace) -> &str {
    match place {
        LinePlace::Line(at) => &text[line_at(text, at)],
        LinePlace::New(_) => "",
    }
}

/// `place` の前に行が無いか。
#[must_use]
pub fn is_first(text: &str, place: LinePlace) -> bool {
    previous(text, place).is_none()
}

/// `place` を `new` にした本文と、書いた行の始まり。空の行は残さない (今ある行なら消す)。
#[must_use]
pub fn write_line(text: &str, place: LinePlace, new: &str) -> (String, usize) {
    let mut out = text.to_string();
    let blank = new.trim().is_empty();
    match place {
        LinePlace::Line(at) => {
            let Range { start, end } = line_at(text, at);
            if !blank {
                out.replace_range(start..end, new);
            } else if end < text.len() {
                out.replace_range(start..end + 1, "");
            } else {
                out.truncate(start.saturating_sub(1));
            }
            (out, start)
        }
        LinePlace::New(at) if blank => (out, at),
        LinePlace::New(at) if at < text.len() => {
            let at = line_at(text, at).start;
            out.insert_str(at, &format!("{new}\n"));
            (out, at)
        }
        LinePlace::New(at) => {
            if at > text.len() || !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            let start = out.len();
            out.push_str(new);
            (out, start)
        }
    }
}

/// 欄で確定した文 `typed` を `place` に書いた本文と、書いた後の行。空のままの行 (連の区切り) は、打って消しただけなので残す。字のある行を
/// 空にしたら、その行は消え、同じ所のまだ無い行を指す。
#[must_use]
pub fn retype_line(text: &str, place: LinePlace, typed: &str) -> (String, LinePlace) {
    let blank = |line: &str| line.trim().is_empty();
    if matches!(place, LinePlace::Line(_)) && blank(typed) && blank(line_text(text, place)) {
        return (text.to_string(), place);
    }
    let (text, start) = write_line(text, place, typed);
    (text, if blank(typed) { LinePlace::New(start) } else { LinePlace::Line(start) })
}

/// 行 `wrote` を書いて本文が `delta` byte 伸びたときの、ほかの行 `place` の行き先。
#[must_use]
pub fn after_write(place: LinePlace, wrote: LinePlace, delta: isize) -> LinePlace {
    let (LinePlace::Line(edited) | LinePlace::New(edited)) = wrote;
    let moved = |at: usize| {
        let below = at > edited || at == edited && matches!(wrote, LinePlace::New(_));
        if below { at.saturating_add_signed(delta) } else { at }
    };
    match place {
        LinePlace::Line(at) => LinePlace::Line(moved(at)),
        LinePlace::New(at) => LinePlace::New(moved(at)),
    }
}

/// 打ちかけの行 `typed` を `at` で 2 行に分ける。分けた片方が空なら、本文には書かず、空の行をそこに開く。
#[must_use]
pub fn split_line(text: &str, place: LinePlace, typed: &str, at: usize) -> LineEdit {
    let (head, tail) = typed.split_at(split_point(typed, at));
    let (head, tail) = (head.trim_end(), tail.trim_start());
    if tail.is_empty() {
        let (text, start) = write_line(text, place, head);
        let next = if head.trim().is_empty() { start } else { start + head.len() + 1 };
        return LineEdit { text, open: LinePlace::New(next), caret: 0 };
    }
    if head.trim().is_empty() {
        let (text, start) = write_line(text, place, tail);
        return LineEdit { text, open: LinePlace::New(start), caret: 0 };
    }
    let (text, start) = write_line(text, place, &format!("{head}\n{tail}"));
    LineEdit { text, open: LinePlace::Line(start + head.len() + 1), caret: 0 }
}

/// 打ちかけの行 `typed` を前の行の終わりにつなぐ。前の行が無ければ `None`。
#[must_use]
pub fn join_line(text: &str, place: LinePlace, typed: &str) -> Option<LineEdit> {
    let before = previous(text, place)?;
    let previous = &text[before.clone()];
    if typed.trim().is_empty() {
        let (text, _) = write_line(text, place, "");
        return Some(LineEdit { text, open: LinePlace::Line(before.start), caret: before.len() });
    }
    if previous.trim().is_empty() {
        // 空の行を消すだけ。
        let (written, start) = write_line(text, place, typed);
        let (text, _) = write_line(&written, LinePlace::Line(before.start), "");
        let gone = before.end + 1 - before.start;
        return Some(LineEdit { text, open: LinePlace::Line(start.saturating_sub(gone)), caret: 0 });
    }
    let (text, _) = write_line(text, place, "");
    // そのままつなぐと別の語やルビになる所だけ、空ける (「雪」と「空」)。
    let words = |line: &str| -> Vec<(UnitKind, String, Option<String>)> {
        let word = |u: LyricUnit| (u.kind, line[u.base].to_string(), u.ruby.map(|r| line[r].to_string()));
        parse(line).into_iter().flat_map(|l| l.units).map(word).collect()
    };
    let apart = [words(previous), words(typed)].concat();
    let gap = if words(&format!("{previous}{typed}")) == apart { "" } else { " " };
    let caret = previous.len() + gap.len();
    let (text, _) = write_line(&text, LinePlace::Line(before.start), &format!("{previous}{gap}{typed}"));
    Some(LineEdit { text, open: LinePlace::Line(before.start), caret })
}

/// 打ちかけの行に複数の行を貼った `typed` (改行を含む) を書く。`at` は `typed` の中のカーソル。
#[must_use]
pub fn paste_lines(text: &str, place: LinePlace, typed: &str, at: usize) -> LineEdit {
    let (text, start) = write_line(text, place, typed);
    let line = line_at(typed, at).start;
    LineEdit { text, open: LinePlace::Line(start + line), caret: at - line }
}

/// `place` を確定した後に続けて打つ行。終わりの行の次は、まだ無い行。空のまま確定したまだ無い行からは、そこに来る行へ (終わりなら
/// `None` = 打ち終わり)。
#[must_use]
pub fn next_line(text: &str, place: LinePlace) -> Option<LinePlace> {
    let next = match place {
        LinePlace::Line(at) => line_at(text, at).end + 1,
        LinePlace::New(at) if at < text.len() => at,
        LinePlace::New(_) => return None,
    };
    Some(if next > text.len() { LinePlace::New(next) } else { LinePlace::Line(next) })
}

/// 欄の外で本文が `old` から `new` に変わった (取り消しなど) ときの、`place` の行とカーソル `caret` の行き先。変わっていない行には付いて
/// 行き、行ごと無くなったら、そこに入る新しい行になる。
#[must_use]
pub fn follow(old: &str, new: &str, place: LinePlace, caret: usize) -> (LinePlace, usize) {
    let lines = |text: &'_ str| -> Vec<String> { if text.is_empty() { Vec::new() } else { text.split('\n').map(Into::into).collect() } };
    let start = |lines: &[String], i: usize| lines[..i].iter().map(|l| l.len() + 1).sum::<usize>();
    let (a, b) = (lines(old), lines(new));
    // 行の番号。まだ無い行なら、その手前に入る行。
    let i = match place {
        LinePlace::New(at) if at >= old.len() => a.len(),
        LinePlace::Line(at) | LinePlace::New(at) => old[..line_at(old, at).start].matches('\n').count().min(a.len()),
    };
    let blank = matches!(place, LinePlace::New(_)) || i == a.len();
    // 頭と尻の同じ行。同じ字の行が並んでいて、どちらとも取れるなら、残っている方とみなす。
    let head = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let tail = a.iter().rev().zip(b.iter().rev()).take_while(|(a, b)| a == b).count();
    let kept = if a.len() - i <= tail {
        Some(b.len() + i - a.len())
    } else {
        Some(i).filter(|i| *i < head || blank && *i == head)
    };
    if let Some(k) = kept {
        let at = start(&b, k);
        return if blank { (LinePlace::New(at), 0) } else { (LinePlace::Line(at), caret.min(a[i].len())) };
    }
    let tail = tail.min(a.len().min(b.len()) - head);
    let top = start(&b, head);
    if head + tail == b.len() {
        return (LinePlace::New(top), 0);
    }
    // 残りは字で比べる (分けた・つないだ・書き換えた行)。
    let (was, now) = (a[head..a.len() - tail].join("\n"), b[head..b.len() - tail].join("\n"));
    let at = start(&a, i) - start(&a, head) + if blank { 0 } else { caret.min(a[i].len()) };
    let same = |(a, b): &(char, char)| a == b;
    let same_head: usize = was.chars().zip(now.chars()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
    let same_tail: usize = was[same_head..].chars().rev().zip(now[same_head..].chars().rev()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
    let from_end = was.len() - at;
    let moved = top + if from_end <= same_tail { now.len() - from_end } else { at.min(same_head) };
    let to = line_at(new, moved).start;
    if blank && moved == to { (LinePlace::New(moved), 0) } else { (LinePlace::Line(to), moved - to) }
}

/// `place` の前の行の範囲。
fn previous(text: &str, place: LinePlace) -> Option<Range<usize>> {
    let start = match place {
        LinePlace::Line(at) => line_at(text, at).start,
        LinePlace::New(at) if at >= text.len() && !text.is_empty() && !text.ends_with('\n') => return Some(line_at(text, text.len())),
        LinePlace::New(at) => at,
    };
    (start > 0).then(|| line_at(text, start - 1))
}

/// 行 `line` を `at` で分けるときの、実際に分ける所。漢字とルビ `明日(あした)` の途中では境目に寄せる: 字の中なら頭、括弧に
/// 入っていればその後ろ。
fn split_point(line: &str, at: usize) -> usize {
    let at = line.floor_char_boundary(at);
    let units: Vec<LyricUnit> = parse(line).into_iter().flat_map(|l| l.units).collect();
    let mut k = 0;
    while k < units.len() {
        let first = k;
        let Some(mut ruby) = units[k].ruby.clone() else {
            k += 1;
            continue;
        };
        // 1 つの括弧を、続くかなが 1 音ずつ分け合う (「迷う」の後の `(まよう)`)。
        while let Some(next) = units.get(k + 1).and_then(|u| u.ruby.clone()).filter(|r| r.start == ruby.end && !r.is_empty()) {
            ruby = next;
            k += 1;
        }
        let base = units[first].base.start..units[k].base.end;
        let close = ruby.end + line[ruby.end..].chars().next().map_or(0, char::len_utf8);
        if base.start < at && at < base.end {
            return base.start;
        }
        if base.end <= at && at < close {
            return close;
        }
        k += 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` でカーソルを書いた字。
    fn caret(s: &str) -> (String, usize) {
        (s.replace('|', ""), s.find('|').expect("カーソル"))
    }

    /// 書き換えた後の本文に、続けて打つ所を `|` で書く (まだ無い行は、そこに `+|` の行を入れる)。
    fn shown(edit: &LineEdit) -> String {
        let mut text = edit.text.clone();
        match edit.open {
            LinePlace::Line(at) => {
                let start = line_at(&text, at).start;
                assert_eq!(start, at, "行の頭を指す");
                text.insert(start + edit.caret, '|');
            }
            LinePlace::New(at) => {
                assert_eq!(edit.caret, 0);
                text = write_line(&text, LinePlace::New(at), "+|").0;
            }
        }
        text.replace('\n', "/")
    }

    /// 本文 `text` (行は `/` で区切る) の `line` 番目の行。行が無ければ、そこに入る新しい行。
    fn place(text: &str, line: usize) -> (String, LinePlace) {
        let text = text.replace('/', "\n");
        let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
        let place = starts.get(line).filter(|_| !text.is_empty()).map_or(LinePlace::New(text.len()), |&at| LinePlace::Line(at));
        (text, place)
    }

    #[test]
    fn 書いた行だけが変わり_空の行は残らない() {
        let write = |text: &str, line, new: &str| {
            let (text, place) = place(text, line);
            write_line(&text, place, new).0.replace('\n', "/")
        };
        assert_eq!(write("あ/い/う", 1, "え"), "あ/え/う");
        assert_eq!([0, 1, 2].map(|line| write("あ/い/う", line, " ")), ["い/う", "あ/う", "あ/い"]);
        assert_eq!((write("あ", 0, ""), write("", 0, "え"), write("あ", 1, "え")), (String::new(), "え".into(), "あ/え".into()));
        assert_eq!(write("あ", 1, " "), "あ");
        assert_eq!(write_line("あ\nい", LinePlace::New(4), "え").0, "あ\nえ\nい");
        // 終わりの空の行の下に足す。
        assert_eq!(write_line("あ\n", LinePlace::New(5), "え"), ("あ\n\nえ".into(), 5));
        assert_eq!(write_line("", LinePlace::New(1), "え"), ("\nえ".into(), 1));
    }

    #[test]
    fn 行をカーソルで分ける() {
        let split = |text: &str, line, typed: &str| {
            let (text, place) = place(text, line);
            let (typed, at) = caret(typed);
            shown(&split_line(&text, place, &typed, at))
        };
        assert_eq!(split("あ/いう/え", 1, "い|う"), "あ/い/|う/え");
        assert_eq!(split("いう", 0, "い |う"), "い/|う", "分け目の空白は残さない");
        assert_eq!(split("いう/え", 0, "いう|"), "いう/+|/え", "終わりなら、空の行を次に開く");
        assert_eq!(split("いう", 0, "いう|"), "いう/+|");
        assert_eq!(split("あ/いう", 1, "|いう"), "あ/+|/いう", "頭なら、空の行を手前に開く");
        assert_eq!(split("あ", 1, "い|う"), "あ/い/|う", "まだ無い行も分けられる");
        assert_eq!(split("あ", 1, "|"), "あ/+|");
        assert_eq!(split("あ//い", 2, "|"), "あ//+|", "手前の空の行は残る");
        // 漢字の並びは打った所、漢字とルビの途中は境目。
        assert_eq!(split("雪空", 0, "雪|空"), "雪/|空");
        assert_eq!(split("明日(あした)は", 0, "明|日(あした)は"), "+|/明日(あした)は");
        assert_eq!(split("明日(あした)は", 0, "明日|(あした)は"), "明日(あした)/|は");
        assert_eq!(split("明日(あした)は", 0, "明日(あし|た)は"), "明日(あした)/|は");
        assert_eq!(split("まあ(まあ)よ", 0, "ま|あ(まあ)よ"), "+|/まあ(まあ)よ", "かなの組も");
        assert_eq!(split("あ迷う(お)よ", 0, "あ迷|う(お)よ"), "あ迷/|う(お)よ");
    }

    #[test]
    fn 前の行につなぐ() {
        let join = |text: &str, line, typed: &str| {
            let (text, place) = place(text, line);
            join_line(&text, place, typed).map_or("-".into(), |e| shown(&e))
        };
        assert_eq!(join("あ/い/う", 1, "いえ"), "あ|いえ/う");
        assert_eq!(join("あ/い", 0, "あ"), "-");
        assert_eq!(join("", 0, "あ"), "-");
        assert_eq!(join("雪/空", 1, "空"), "雪 |空", "1 つの語にしない");
        assert_eq!(join("雪/の空", 1, "の空"), "雪|の空");
        assert_eq!(join("ねえ/(ねえ)", 1, "(ねえ)"), "ねえ |(ねえ)", "ルビにしない");
        assert_eq!(join("あ/い/う", 1, ""), "あ|/う", "空にした行は消えるだけ");
        assert_eq!(join("あ", 1, ""), "あ|", "まだ無い行からは、前の行へ戻るだけ");
        assert_eq!(join("あ//い", 2, "い"), "あ/|い", "空の行が先に消える");
        assert_eq!(join("あ//い/う", 2, ""), "あ/|/う", "1 回で消えるのは 1 行");
        assert_eq!(join("あ//い", 2, ""), "あ/|");
        assert_eq!(join("あ/", 2, "い"), "あ|い/", "本文の終わりの改行は行に数えない");
    }

    #[test]
    fn 取り消しで本文が変わっても_同じ行に付いて行く() {
        let to = |old: &str, line, caret, new: &str| {
            let ((old, place), new) = (place(old, line), new.replace('/', "\n"));
            let (open, caret) = follow(&old, &new, place, caret);
            shown(&LineEdit { text: new, open, caret })
        };
        assert_eq!(to("あいう/ひる/よる", 1, 0, "あ/ひる/よる"), "あ/|ひる/よる", "前の行が縮んだ");
        assert_eq!(to("い/う", 1, 0, "いう"), "い|う", "分けたのを戻す");
        assert_eq!(to("いう", 0, 3, "い/う"), "い/|う", "つないだのを戻す");
        assert_eq!(to("あ/い/う", 1, 0, "あ/う"), "あ/+|/う", "足した行を戻す");
        assert_eq!(to("あ/い", 1, 0, "あ"), "あ/+|");
        assert_eq!(to("い", 0, 0, ""), "+|");
        assert_eq!(to("あ/う", 1, 0, "あ/い/う"), "あ/い/|う", "手前に行が増えた");
        assert_eq!(to("あ/か/う", 1, 3, "あ/き/う"), "あ/き|/う", "書き換えたのを戻す");
        // 隣の行と頭の字が同じでも、同じ字の行が並んでいても、別の行へは移らない。
        assert_eq!(to("あ/いえ", 1, 0, "あ/いう/いえ"), "あ/いう/|いえ");
        assert_eq!(to("あ/ら/ら/う", 2, 0, "あ/ら/う"), "あ/|ら/う");
        assert_eq!(follow("あ\nいう\nいえ", "あ\nいえ", LinePlace::New(11), 0), (LinePlace::New(4), 0));
        assert_eq!(follow("あ\nい", "あ", LinePlace::New(8), 0), (LinePlace::New(4), 0));
        assert_eq!(follow("あ\n\nい", "あ\n", LinePlace::Line(5), 0), (LinePlace::New(5), 0), "終わりの空の行の下");
        // まだ無い行。
        for (typed, len) in [("x", 1), ("よ", 3)] {
            let old = format!("あさ{typed}\nひる");
            assert_eq!(follow(&old, "あさ\nひる", LinePlace::New(7 + len), 0), (LinePlace::New(7), 0));
        }
        assert_eq!(write_line("あさ\nひる", LinePlace::New(8), "き").0, "あさ\nき\nひる", "行の途中へは入らない");
    }

    #[test]
    fn 複数の行を貼る() {
        let paste = |text: &str, line, typed: &str| {
            let (text, place) = place(text, line);
            let (typed, at) = caret(&typed.replace('/', "\n"));
            shown(&paste_lines(&text, place, &typed, at))
        };
        assert_eq!(paste("あ/い/う", 1, "いえ/お/か|き"), "あ/いえ/お/か|き/う");
        assert_eq!(paste("", 0, "え/お|"), "え/お|");
    }

    #[test]
    fn 確定した後に続けて打つ行() {
        use LinePlace::{Line, New};
        let cases = [
            ("あ\nいう", Line(0), Some(Line(4))),
            ("あ\nいう", Line(4), Some(New(11))),
            ("あ\n", Line(0), Some(Line(4))),
            ("あ\n", Line(4), Some(New(5))),
            ("あ\nいう", New(4), Some(Line(4))),
            ("あ\nいう", New(11), None),
            ("", New(0), None),
        ];
        for (text, place, want) in cases {
            assert_eq!(next_line(text, place), want, "{text:?} {place:?}");
        }
    }
}
