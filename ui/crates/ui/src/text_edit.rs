//! 1 行テキストの編集モデル (描画も入力層も知らない純粋なロジック)。`text_input` が focus 中の文をこれで持つ。
//!
//! - **文の変更は [`TextEditor::replace`] の 1 口だけ** — undo の記録もここが無条件で取るので、記録の漏れる編集が無い。
//! - 選択は `anchor` (固定する端) と `cursor` (動く端) の 2 点。等しければ選択なし。どちらも常に文字の境目。
//! - カーソルは **書記素** (見た目の 1 文字。結合文字の濁点・絵文字の連結も 1 つ) 単位で動く。
//! - 単語は辞書を使わず、同じ字種の並びで切る ([`word_range`])。Ctrl+矢印とダブルクリックが同じ切れ目を使う。

use std::collections::VecDeque;

use unicode_segmentation::UnicodeSegmentation;

/// undo で戻せる段数の上限 (超えたら古いものから捨てる)。
const MAX_UNDO: usize = 500;

/// 編集の種類。続けて起きた同じ種類の編集を undo の 1 段にまとめる判断に使う ([`Change::absorb`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditKind {
    /// 1 文字ずつの打ち込み。
    Type,
    Backspace,
    Delete,
    /// IME の変換 (変換を始めたときの選択の削除と、その確定)。
    Compose,
    /// 貼り付け・切り取りなど、必ず単独で 1 段になるもの。
    Other,
}

/// undo の 1 段: `at` にあった `removed` を `inserted` に替えた。
#[derive(Debug)]
struct Change {
    at: usize,
    removed: String,
    inserted: String,
    /// 編集する前の `(anchor, cursor)`。
    before: (usize, usize),
    kind: EditKind,
}

impl Change {
    /// 直後に起きた編集 (`lo` から `removed` を消して `new` を入れた) を、この段にまとめられるならまとめる。
    fn absorb(&mut self, lo: usize, removed: &str, new: &str, kind: EditKind) -> bool {
        let end = self.at + self.inserted.len();
        // 変換を始めたときに消した選択と、その確定は 1 つの操作 (確定が打ち込みとして届く IME でも)。
        if self.kind == EditKind::Compose && self.inserted.is_empty() && removed.is_empty() && lo == self.at {
            self.inserted.push_str(new);
            self.kind = kind;
            return true;
        }
        if self.kind != kind {
            return false;
        }
        match kind {
            EditKind::Type if removed.is_empty() && lo == end && !starts_new_unit(&self.inserted, new) => {
                self.inserted.push_str(new);
                true
            }
            EditKind::Backspace if new.is_empty() && self.inserted.is_empty() && lo + removed.len() == self.at => {
                self.removed.insert_str(0, removed);
                self.at = lo;
                true
            }
            EditKind::Delete if new.is_empty() && self.inserted.is_empty() && lo == self.at => {
                self.removed.push_str(removed);
                true
            }
            _ => false,
        }
    }
}

/// 打ち込みの段をここで切るか (空白・句読点の後に次の語が始まった)。
fn starts_new_unit(typed: &str, new: &str) -> bool {
    let ends = |c: char| c.is_whitespace() || matches!(c, '、' | '。');
    typed.chars().next_back().is_some_and(ends) && !new.chars().next().is_some_and(ends)
}

/// 編集中の文とカーソル、undo の履歴。
#[derive(Debug, Default)]
pub(crate) struct TextEditor {
    text: String,
    cursor: usize,
    anchor: usize,
    undo: VecDeque<Change>,
    redo: Vec<Change>,
    /// 次の編集を直前の段にまとめてよいか (カーソルを動かした / undo したら切れる)。
    may_absorb: bool,
}

impl TextEditor {
    /// `text` の編集を始める (全選択。履歴は空)。
    pub(crate) fn begin(&mut self, text: &str) {
        *self = Self { text: text.to_string(), cursor: text.len(), ..Self::default() };
    }

    /// 始めてからまだ文を変えていないか (変えて元に戻した後は、やり直せるので `false`)。
    pub(crate) fn is_untouched(&self) -> bool {
        self.undo.is_empty() && self.redo.is_empty()
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    pub(crate) fn anchor(&self) -> usize {
        self.anchor
    }

    /// 選択範囲 `(始まり, 終わり)`。選択なしなら両端が等しい。
    pub(crate) fn selection(&self) -> (usize, usize) {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }

    /// 選択している文字列 (選択なしなら `None`)。
    pub(crate) fn selected_text(&self) -> Option<&str> {
        let (lo, hi) = self.selection();
        (lo != hi).then(|| &self.text[lo..hi])
    }

    pub(crate) fn select(&mut self, anchor: usize, cursor: usize) {
        let to = (floor_boundary(&self.text, anchor), floor_boundary(&self.text, cursor));
        if to != (self.anchor, self.cursor) {
            self.may_absorb = false;
        }
        (self.anchor, self.cursor) = to;
    }

    pub(crate) fn select_all(&mut self) {
        self.select(0, self.text.len());
    }

    /// カーソルを `to` へ。`extend` なら `anchor` を残して選択を伸ばす。
    pub(crate) fn move_to(&mut self, to: usize, extend: bool) {
        self.select(if extend { self.anchor } else { to }, to);
    }

    /// ← / → (`word` = 単語ごと)。選択があって伸ばさないなら、1 文字動く代わりに選択の端へ寄せる。
    pub(crate) fn step(&mut self, forward: bool, word: bool, extend: bool) {
        let (lo, hi) = self.selection();
        let to = if lo != hi && !extend && !word {
            if forward { hi } else { lo }
        } else {
            self.neighbor(forward, word)
        };
        self.move_to(to, extend);
    }

    /// Backspace / Delete (`word` = 単語ごと)。選択があれば選択を消す。文が変わったら `true`。
    pub(crate) fn erase(&mut self, forward: bool, word: bool) -> bool {
        let (lo, hi) = self.selection();
        if lo != hi {
            return self.replace(lo, hi, "", EditKind::Other);
        }
        let to = self.neighbor(forward, word);
        let kind = match (word, forward) {
            (true, _) => EditKind::Other,
            (false, true) => EditKind::Delete,
            (false, false) => EditKind::Backspace,
        };
        self.replace(to.min(self.cursor), to.max(self.cursor), "", kind)
    }

    fn neighbor(&self, forward: bool, word: bool) -> usize {
        match (forward, word) {
            (false, false) => {
                let before = &self.text[..self.cursor];
                self.cursor - before.graphemes(true).next_back().map_or(0, str::len)
            }
            (true, false) => self.cursor + self.text[self.cursor..].graphemes(true).next().map_or(0, str::len),
            (false, true) => word_left(&self.text, self.cursor),
            (true, true) => word_right(&self.text, self.cursor),
        }
    }

    /// 選択を `new` に置き換える。文が変わったら `true`。
    pub(crate) fn insert(&mut self, new: &str, kind: EditKind) -> bool {
        let (lo, hi) = self.selection();
        self.replace(lo, hi, new, kind)
    }

    /// `lo..hi` を `new` に置き換え、カーソルをその後ろに置く。文が変わったら `true`。
    pub(crate) fn replace(&mut self, lo: usize, hi: usize, new: &str, kind: EditKind) -> bool {
        let lo = floor_boundary(&self.text, lo);
        let hi = floor_boundary(&self.text, hi).max(lo);
        if lo == hi && new.is_empty() {
            return false;
        }
        self.redo.clear();
        let removed = &self.text[lo..hi];
        let absorbed = self.may_absorb && self.undo.back_mut().is_some_and(|last| last.absorb(lo, removed, new, kind));
        if !absorbed {
            if self.undo.len() == MAX_UNDO {
                self.undo.pop_front();
            }
            self.undo.push_back(Change {
                at: lo,
                removed: removed.to_string(),
                inserted: new.to_string(),
                before: (self.anchor, self.cursor),
                kind,
            });
        }
        self.text.replace_range(lo..hi, new);
        self.cursor = lo + new.len();
        self.anchor = self.cursor;
        self.may_absorb = true;
        true
    }

    /// 1 段戻す。戻すものが無ければ `false`。
    pub(crate) fn undo(&mut self) -> bool {
        let Some(c) = self.undo.pop_back() else { return false };
        self.text.replace_range(c.at..c.at + c.inserted.len(), &c.removed);
        (self.anchor, self.cursor) = c.before;
        self.redo.push(c);
        self.may_absorb = false;
        true
    }

    /// 戻したものを 1 段やり直す。やり直すものが無ければ `false`。
    pub(crate) fn redo(&mut self) -> bool {
        let Some(c) = self.redo.pop() else { return false };
        self.text.replace_range(c.at..c.at + c.removed.len(), &c.inserted);
        self.cursor = c.at + c.inserted.len();
        self.anchor = self.cursor;
        self.undo.push_back(c);
        self.may_absorb = false;
        true
    }
}

/// `at` 以下で一番近い文字の境目。
fn floor_boundary(text: &str, at: usize) -> usize {
    let mut i = at.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// 単語を切る字種。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Hiragana,
    Katakana,
    /// 長音「ー」。ひらがな・カタカナのどちらにも付く。
    LongVowel,
    Kanji,
    Word,
    Other,
}

fn class(grapheme: &str) -> Class {
    match grapheme.chars().next() {
        Some(c) if c.is_whitespace() => Class::Space,
        Some('ー') => Class::LongVowel,
        Some('\u{3041}'..='\u{309F}') => Class::Hiragana,
        Some('\u{30A0}'..='\u{30FF}') => Class::Katakana,
        Some('々' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}') => {
            Class::Kanji
        }
        Some(c) if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Other,
    }
}

/// 隣り合う 2 文字が同じ単語か。
fn joins(a: Class, b: Class) -> bool {
    let kana = |c| matches!(c, Class::Hiragana | Class::Katakana);
    a == b || (a == Class::LongVowel && kana(b)) || (b == Class::LongVowel && kana(a))
}

/// `from` の手前に続く同じ単語の始まり。
fn run_start(text: &str, from: usize) -> usize {
    let mut at = from;
    let mut last = None;
    for g in text[..from].graphemes(true).rev() {
        let c = class(g);
        if last.is_some_and(|l| !joins(c, l)) {
            break;
        }
        last = Some(c);
        at -= g.len();
    }
    at
}

/// `from` から続く同じ単語の終わり。
fn run_end(text: &str, from: usize) -> usize {
    let mut at = from;
    let mut last = None;
    for g in text[from..].graphemes(true) {
        let c = class(g);
        if last.is_some_and(|l| !joins(l, c)) {
            break;
        }
        last = Some(c);
        at += g.len();
    }
    at
}

/// `at` から始まる文字を含む単語の範囲 (ダブルクリックで選ぶ範囲)。文の終わりなら最後の単語。
pub(crate) fn word_range(text: &str, at: usize) -> (usize, usize) {
    let at = floor_boundary(text, at);
    // 1 文字分先から遡れば、`at` の文字を含む単語の始まりになる。
    let next = at + text[at..].graphemes(true).next().map_or(0, str::len);
    let start = run_start(text, next);
    (start, run_end(text, start))
}

/// Ctrl+←: 空白を飛ばして、手前の単語の始まり。
fn word_left(text: &str, at: usize) -> usize {
    run_start(text, text[..at].trim_end().len())
}

/// Ctrl+→: 空白を飛ばして、次の単語の終わり。
fn word_right(text: &str, at: usize) -> usize {
    let rest = &text[at..];
    run_end(text, at + (rest.len() - rest.trim_start().len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str, cursor: usize) -> TextEditor {
        let mut e = TextEditor::default();
        e.begin(text);
        e.move_to(cursor, false);
        e
    }

    fn type_all(e: &mut TextEditor, s: &str) {
        for c in s.chars() {
            e.insert(&c.to_string(), EditKind::Type);
        }
    }

    #[test]
    fn typing_is_undone_word_by_word_and_redone() {
        let mut e = editor("", 0);
        type_all(&mut e, "ab cd");
        assert!(e.undo());
        assert_eq!(e.text(), "ab ");
        assert!(e.undo());
        assert_eq!(e.text(), "");
        assert!(!e.undo(), "戻すものが無い");
        assert!(e.redo() && e.redo());
        assert_eq!((e.text(), e.cursor()), ("ab cd", 5));
        assert!(!e.redo());
    }

    #[test]
    fn undo_restores_the_replaced_selection() {
        let mut e = editor("abc", 0);
        e.select(2, 0);
        type_all(&mut e, "xy");
        assert_eq!(e.text(), "xyc");
        assert!(e.undo());
        assert_eq!((e.text(), e.anchor(), e.cursor()), ("abc", 2, 0));
    }

    #[test]
    fn moving_the_caret_splits_undo_steps_and_a_new_edit_drops_redo() {
        let mut e = editor("", 0);
        type_all(&mut e, "ab");
        e.step(false, false, false);
        type_all(&mut e, "X");
        assert_eq!(e.text(), "aXb");
        e.undo();
        assert_eq!((e.text(), e.cursor()), ("ab", 1));
        type_all(&mut e, "Y");
        assert!(!e.redo(), "新しく打ったら、やり直しは消える");
        assert_eq!(e.text(), "aYb");
    }

    #[test]
    fn repeated_deletes_are_one_step() {
        let mut e = editor("あいうえお", 6);
        assert!(e.erase(false, false) && e.erase(false, false));
        assert_eq!(e.text(), "うえお");
        assert!(!e.erase(false, false), "先頭では何も消えない");
        assert!(e.erase(true, false) && e.erase(true, false));
        assert_eq!(e.text(), "お");
        e.undo();
        assert_eq!(e.text(), "うえお");
        e.undo();
        assert_eq!((e.text(), e.cursor()), ("あいうえお", 6));
    }

    #[test]
    fn ime_conversion_over_a_selection_is_one_step() {
        for kind in [EditKind::Compose, EditKind::Type] {
            let mut e = editor("", 0);
            e.begin("古い文");
            e.insert("", EditKind::Compose);
            e.insert("新しい", kind);
            assert_eq!(e.text(), "新しい");
            e.undo();
            assert_eq!((e.text(), e.selection()), ("古い文", (0, 9)));
        }
    }

    #[test]
    fn undo_history_is_bounded() {
        let mut e = editor("", 0);
        for _ in 0..MAX_UNDO + 10 {
            e.insert("a", EditKind::Other);
        }
        while e.undo() {}
        assert_eq!(e.text().len(), 10);
    }

    #[test]
    fn caret_steps_over_whole_graphemes() {
        // 家族の絵文字 (ZWJ で連結) と、結合文字の濁点。
        let family = "👨‍👩‍👧";
        let text = format!("a{family}か\u{3099}");
        let mut e = editor(&text, 1);
        e.step(true, false, false);
        assert_eq!(e.cursor(), 1 + family.len());
        e.step(true, false, false);
        assert_eq!(e.cursor(), text.len());
        e.erase(false, false);
        e.erase(false, false);
        assert_eq!(e.text(), "a");
    }

    #[test]
    fn word_steps_skip_spaces_and_stop_at_script_changes() {
        let text = "foo  bar夜明けのラーメン";
        let stops = |forward: bool| {
            let mut e = editor(text, if forward { 0 } else { text.len() });
            let mut out = Vec::new();
            loop {
                let before = e.cursor();
                e.step(forward, true, false);
                if e.cursor() == before {
                    return out;
                }
                out.push(if forward { &text[..e.cursor()] } else { &text[e.cursor()..] });
            }
        };
        assert_eq!(stops(true), ["foo", "foo  bar", "foo  bar夜明", "foo  bar夜明けの", text]);
        assert_eq!(stops(false), ["ラーメン", "けのラーメン", "夜明けのラーメン", "bar夜明けのラーメン", text]);
    }

    #[test]
    fn word_step_moves_from_the_caret_even_with_a_selection() {
        let mut e = editor("aa bb cc", 0);
        e.select(0, 5);
        e.step(true, true, false);
        assert_eq!(e.selection(), (8, 8));
        e.step(false, true, true);
        assert_eq!((e.anchor(), e.cursor()), (8, 6));
        assert!(e.erase(false, true), "選択があれば選択だけ消す");
        assert_eq!(e.text(), "aa bb ");
        assert!(e.erase(false, true));
        assert_eq!(e.text(), "aa ");
    }

    #[test]
    fn word_range_covers_the_run_under_the_pointer() {
        let text = "abc あいう";
        assert_eq!(word_range(text, 1), (0, 3));
        assert_eq!(word_range(text, 3), (3, 4));
        assert_eq!(word_range(text, 7), (4, 13));
        assert_eq!(word_range(text, text.len()), (4, 13));
        assert_eq!(word_range("らーめん", 0), (0, 12));
        assert_eq!(word_range("", 0), (0, 0));
    }
}
