//! 歌詞の本文 (漢字かな交じり) とノートの対応 (`docs/plan_daw_screen_mv.md` P5)。
//!
//! 本文 ([`crate::model::MidiContent::lyric_text`]) が原本で、ノートは歌う字を持たない。どのノートが何を歌うかは、
//! 本文とノートの並びから都度求める ([`Alignment::sung`])。書式:
//!
//! - 1 行 = 1 フレーズ (空行は無視)。
//! - かなは 1 モーラずつノートへ (拗音は 1 モーラ — [`crate::voicevox::split_into_morae`])。
//! - 漢字 (かな以外の文字の並び) の読みは、直後のルビ `明日(あした)` / `明日（あした）` か、無ければ
//!   VOICEVOX の `/audio_query` で取った読み ([`crate::model::MidiContent::lyric_readings`])。
//! - かなの直後のルビ `迷う(お)` は、その音の数だけ手前のかなに付く。続くかなより多ければ、その前の漢字までまとめて受け持つ
//!   `迷う(まよお)` ([`give_ruby`])。間に空白があるか、中がかなでない括弧はルビにしない (中も歌う)。
//! - ルビは書いたとおりに歌う。
//! - `ー` はメリスマ (直前の母音を伸ばすノート)。
//! - 空白・句読点・括弧は表示だけでノートを取らない。
//! - 助詞の「は」「へ」は「わ」「え」、お段の長音の「う」(そうだよ) は「お」と、発音どおりに歌う。どれに当たるかは
//!   VOICEVOX の読みで決める ([`spoken_kana`])。ルビとカタカナは字のまま歌う。
//!
//! ノートとの対応は**前から順に** 1 モーラ = 1 ノート (時刻順)。読みが分からない漢字に当たったら
//! そこで止める (その先を勝手に割り当てない)。余ったモーラ / ノートは印として返す。
//!
//! 本文も読みも変わらずノートだけを足す・消す・動かすと、後ろのノートが歌う字は 1 つずつずれる。

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use crate::model::Note;

/// 本文の 1 かたまり。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricUnit {
    pub kind: UnitKind,
    /// 本文での表示部分 (ルビ付きならルビの前の部分) の byte 範囲。
    pub base: Range<usize>,
    /// ルビの中身 (括弧を除く) の byte 範囲。
    pub ruby: Option<Range<usize>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// かな 1 モーラ。
    Kana,
    /// 漢字などの並び (読みはルビか読みの表)。送り仮名まで 1 つのルビが受け持つ「迷う(まよお)」と、かなより音の多いルビの
    /// 付いたかなも。
    Kanji,
    /// `ー` (直前の母音を伸ばす 1 ノート)。
    Melisma,
    /// 空白・句読点 (ノートを取らない)。
    Skip,
}

/// 本文の 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricLine {
    /// 行の byte 範囲 (改行を除く)。
    pub range: Range<usize>,
    pub units: Vec<LyricUnit>,
}

/// 本文を行とかたまりに割る。
#[must_use]
pub fn parse(text: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let range = start..start + line.len();
        start = range.end + 1;
        let units = parse_line(text, range.clone());
        if units.iter().any(|u| u.kind != UnitKind::Skip) {
            lines.push(LyricLine { range, units });
        }
    }
    lines
}

fn parse_line(text: &str, range: Range<usize>) -> Vec<LyricUnit> {
    let line = &text[range.clone()];
    let chars: Vec<(usize, char)> = line.char_indices().map(|(i, c)| (range.start + i, c)).collect();
    let end_of = |k: usize| chars.get(k).map_or(range.end, |(i, _)| *i);
    let mut units = Vec::new();
    let mut k = 0;
    while k < chars.len() {
        let (pos, ch) = chars[k];
        if is_prolonged(ch) {
            units.push(LyricUnit { kind: UnitKind::Melisma, base: pos..end_of(k + 1), ruby: None });
            k += 1;
        } else if is_kana(ch) {
            let end = mora_end(text, pos, range.end);
            units.push(LyricUnit { kind: UnitKind::Kana, base: pos..end, ruby: None });
            k += text[pos..end].chars().count();
        } else if let Some((ruby, next)) = kana_ruby(text, &chars, k, &units) {
            give_ruby(text, &mut units, ruby);
            k = next;
        } else if is_skip(ch) {
            units.push(LyricUnit { kind: UnitKind::Skip, base: pos..end_of(k + 1), ruby: None });
            k += 1;
        } else {
            let mut e = k + 1;
            while e < chars.len() && is_kanji_like(chars[e].1) {
                e += 1;
            }
            let base = pos..end_of(e);
            let (ruby, next) = parse_ruby(&chars, e, range.end);
            units.push(LyricUnit { kind: UnitKind::Kanji, base, ruby });
            k = next;
        }
    }
    units
}

/// `start` から始まる 1 モーラの終わり。拗音・促音の小書きは直前と 1 モーラ (`split_into_morae` と同じ規則)。
fn mora_end(text: &str, start: usize, limit: usize) -> usize {
    let mut chars = text[start..limit].char_indices().skip(1);
    chars.find(|(_, c)| !crate::voicevox::is_small_kana(*c)).map_or(limit, |(i, _)| start + i)
}

/// `chars[k]` から、直前のかなに付くルビ (かなだけの括弧) が始まれば、その中身の範囲と次の位置。
fn kana_ruby(text: &str, chars: &[(usize, char)], k: usize, units: &[LyricUnit]) -> Option<(Range<usize>, usize)> {
    let last = units.last()?;
    let follows = matches!(last.kind, UnitKind::Kana | UnitKind::Melisma) && last.ruby.is_none() && last.base.end == chars[k].0;
    let (ruby, next) = parse_ruby(chars, k, chars[k].0);
    ruby.filter(|r| follows && !r.is_empty() && text[r.clone()].chars().all(|c| is_kana(c) || is_prolonged(c))).map(|r| (r, next))
}

/// `units` の最後に続くかなへルビ `ruby` を付ける。ルビの音の数だけ手前のかなに 1 音ずつ付き、続くかなより多ければ、続くかなの全部と
/// その直前の漢字が、まとめて受け持つ。
fn give_ruby(text: &str, units: &mut Vec<LyricUnit>, ruby: Range<usize>) {
    let mut morae = Vec::new();
    let mut at = ruby.start;
    while at < ruby.end {
        let end = mora_end(text, at, ruby.end);
        morae.push(at..end);
        at = end;
    }
    let mut first = units.len() - 1;
    // 続いている (間に空白・句読点もルビも無い) かたまりか。
    let joins = |units: &[LyricUnit], k: usize| {
        let u = &units[k];
        u.kind != UnitKind::Skip && u.ruby.is_none() && u.base.end == units[k + 1].base.start
    };
    while units.len() - first < morae.len() && first > 0 && joins(units, first - 1) {
        first -= 1;
        if units[first].kind == UnitKind::Kanji {
            break;
        }
    }
    let kana_only = units[first].kind != UnitKind::Kanji;
    if kana_only && units.len() - first == morae.len() {
        for (u, mora) in units[first..].iter_mut().zip(morae) {
            (u.kind, u.ruby) = (UnitKind::Kana, Some(mora));
        }
    } else {
        let base = units[first].base.start..units[units.len() - 1].base.end;
        units.truncate(first);
        units.push(LyricUnit { kind: UnitKind::Kanji, base, ruby: Some(ruby) });
    }
}

/// `chars[k]` から `(よみ)` / `（よみ）` が始まればその中身の範囲と次の位置。
fn parse_ruby(chars: &[(usize, char)], k: usize, line_end: usize) -> (Option<Range<usize>>, usize) {
    let Some(&(_, open)) = chars.get(k) else { return (None, k) };
    let close = match open {
        '(' => ')',
        '（' => '）',
        _ => return (None, k),
    };
    let Some(off) = chars[k + 1..].iter().position(|(_, c)| *c == close) else { return (None, k) };
    let c = k + 1 + off;
    let inner_start = chars.get(k + 1).map_or(line_end, |(i, _)| *i);
    (Some(inner_start..chars[c].0), c + 1)
}

pub(crate) fn is_prolonged(ch: char) -> bool {
    matches!(ch, 'ー' | 'ｰ' | '〜' | '～')
}

pub(crate) fn is_kana(ch: char) -> bool {
    matches!(ch, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}')
}

fn is_skip(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_ascii_punctuation()
        || matches!(ch, '、' | '。' | '，' | '．' | '！' | '？' | '「' | '」' | '『' | '』' | '・' | '…' | '♪' | '（' | '）')
}

fn is_kanji_like(ch: char) -> bool {
    !is_kana(ch) && !is_prolonged(ch) && !is_skip(ch) && ch != '(' && ch != '（'
}

/// カタカナ → ひらがな (それ以外はそのまま)。
#[must_use]
pub fn to_hiragana(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{30A1}'..='\u{30F6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// 本文 `text` の、かなの直後のルビになる括弧の前に空白を入れて、括弧の中も歌うようにする (版 58 までの本文と、取り込んだ歌詞の
/// 括弧は、ルビのつもりで書いたものではない)。
#[must_use]
pub fn sing_kana_brackets(text: &str) -> String {
    let mut out = text.to_string();
    let units: Vec<LyricUnit> = parse(text).into_iter().flat_map(|l| l.units).collect();
    for u in units.iter().rev().filter(|u| u.ruby.is_some() && text[u.base.clone()].ends_with(|c| is_kana(c) || is_prolonged(c))) {
        // 1 音ずつ付いたルビは、最後のかなの直後にだけ括弧がある。
        if text[u.base.end..].starts_with(['(', '（']) {
            out.insert(u.base.end, ' ');
        }
    }
    out
}

/// 本文の 1 行 `line` から、ルビを除いた表示の字。
#[must_use]
pub fn without_ruby(line: &str) -> String {
    parse(line).iter().flat_map(|l| &l.units).map(|u| &line[u.base.clone()]).collect()
}

/// 1 モーラの置き場所 (どの行のどのかたまりの何モーラ目か) と、ノートが歌うかな。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoraSlot {
    pub line: usize,
    pub unit: usize,
    pub mora_in_unit: usize,
    pub kana: String,
}

/// かたまり `u` の読みのモーラ列。読みが分からない漢字は `None`。
#[must_use]
pub fn unit_morae(text: &str, u: &LyricUnit, readings: &BTreeMap<String, String>) -> Option<Vec<String>> {
    if let Some(ruby) = &u.ruby {
        let written = text[ruby.clone()].replace(is_prolonged, "ー");
        return Some(crate::voicevox::split_into_morae(&written));
    }
    match u.kind {
        UnitKind::Skip => Some(Vec::new()),
        UnitKind::Melisma => Some(vec![crate::voicevox::PROLONGED_SOUND_MARK.to_string()]),
        UnitKind::Kana => Some(vec![text[u.base.clone()].to_string()]),
        UnitKind::Kanji => Some(crate::voicevox::split_into_morae(readings.get(&text[u.base.clone()])?)),
    }
}

/// 読みを VOICEVOX に聞く漢字の並び。読みは送り仮名で変わる (「降る」と「降り」) ので、直後のかなも
/// 付けて聞き ([`ReadingQuery::text`])、返った読みの末尾から送り仮名を外して表に入れる
/// ([`ReadingQuery::strip`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingQuery {
    /// 表の鍵 (漢字の並び)。
    pub surface: String,
    /// 直後のかな (ひらがな)。
    pub okurigana: String,
}

impl ReadingQuery {
    /// VOICEVOX に渡す文。
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}{}", self.surface, self.okurigana)
    }

    /// 返った読み (カタカナ可) から漢字の部分の読み (ひらがな)。送り仮名で終わっていなければ全体。
    ///
    /// VOICEVOX の読みは発音どおりなので、送り仮名とは字が違うことがある (助詞「は」→ ワ、「へ」→ エ、「を」→ オ、
    /// 伸ばす音 → ー)。末尾から 1 字ずつ発音で突き合わせる (字で比べると「温もりは」の 温 が ぬくもりわ になっていた)。
    #[must_use]
    pub fn strip(&self, reading: &str) -> String {
        let r: Vec<char> = to_hiragana(reading).chars().collect();
        let oku: Vec<char> = self.okurigana.chars().collect();
        let matched = oku.len() < r.len() && r.iter().rev().zip(oku.iter().rev()).all(|(&a, &b)| same_sound(a, b));
        let keep = if matched { r.len() - oku.len() } else { r.len() };
        r[..keep].iter().collect()
    }
}

/// 読み (発音) の 1 字 `heard` が、書かれたかな `written` と同じ音か。長音は「そう」→ ソオ、「せい」→ セエ と返る。
fn same_sound(heard: char, written: char) -> bool {
    let spoken = match written {
        'は' => 'わ',
        'へ' => 'え',
        'を' => 'お',
        'ぢ' => 'じ',
        'づ' => 'ず',
        c => c,
    };
    heard == written
        || heard == spoken
        || (heard == 'ー' && matches!(written, 'あ' | 'い' | 'う' | 'え' | 'お'))
        || matches!((heard, written), ('お', 'う') | ('え', 'い'))
}

/// 読みを VOICEVOX に聞く必要のある漢字 (ルビが無いもの) と、書き方と発音が違うかもしれないかなを含む文節
/// ([`phrases_to_hear`]。鍵は文節そのもの、読みは全体の発音)。表に無いものだけ、鍵の重複なし。
#[must_use]
pub fn missing_readings(text: &str, readings: &BTreeMap<String, String>) -> Vec<ReadingQuery> {
    let mut out = reading_queries(text);
    for line in parse(text) {
        for (surface, _) in phrases_to_hear(text, &line) {
            if !out.iter().any(|q| q.surface == surface) {
                out.push(ReadingQuery { surface, okurigana: String::new() });
            }
        }
    }
    out.retain(|q| !readings.contains_key(&q.surface));
    out
}

/// 書き方と発音が違うことのあるかな (ひらがなの「は」「へ」「う」) と、違うときの音。
fn spoken_form(text: &str, u: &LyricUnit) -> Option<(char, &'static str)> {
    // ルビは書いたとおりに歌う。
    if u.ruby.is_some() {
        return None;
    }
    match &text[u.base.clone()] {
        "は" => Some(('わ', "わ")),
        "へ" => Some(('え', "え")),
        "う" => Some(('お', "お")),
        _ => None,
    }
}

/// 行を空白・句読点で切った並びのうち [`spoken_form`] のあるかなを含むもの: `(VOICEVOX に聞く文 = 読みの表の鍵, かたまりの番号)`。
/// ルビは外して漢字のまま、`ー` は除いて聞く (発音は文の形で決まる)。
pub(crate) fn phrases_to_hear(text: &str, line: &LyricLine) -> Vec<(String, Vec<usize>)> {
    let ids: Vec<usize> = (0..line.units.len()).filter(|&k| !text[line.units[k].base.clone()].starts_with(is_prolonged)).collect();
    ids.split(|&k| line.units[k].kind == UnitKind::Skip)
        .filter(|run| run.iter().any(|&k| spoken_form(text, &line.units[k]).is_some()))
        .map(|run| (run.iter().map(|&k| &text[line.units[k].base.clone()]).collect(), run.to_vec()))
        .collect()
}

/// 行の中で書き方と違う音に読まれたかな: かたまりの番号 → 歌う音 (わ / え / お)。まだ聞いていない文節、返った発音と
/// 本文が突き合わない文節のものは入らない (字のまま歌う)。
fn spoken_kana(text: &str, line: &LyricLine, readings: &BTreeMap<String, String>) -> BTreeMap<usize, &'static str> {
    let mut out = BTreeMap::new();
    for (phrase, ids) in phrases_to_hear(text, line) {
        let Some(heard) = readings.get(&phrase) else { continue };
        let heard: Vec<char> = heard.chars().collect();
        let parts: Vec<PhrasePart> = ids
            .iter()
            .map(|&k| {
                let u = &line.units[k];
                if u.kind == UnitKind::Kanji {
                    let known = unit_morae(text, u, readings).map_or(1, |m| m.concat().chars().count());
                    PhrasePart::Kanji(known.max(1))
                } else {
                    PhrasePart::Kana(to_hiragana(&text[u.base.clone()]).chars().collect())
                }
            })
            .collect();
        let mut at = vec![0; parts.len()];
        if !match_phrase(&parts, &heard, 0, 0, &mut at, &mut std::collections::HashSet::new()) {
            continue;
        }
        for (&k, &pos) in ids.iter().zip(&at) {
            if let Some((sound, kana)) = spoken_form(text, &line.units[k])
                && heard[pos] == sound
            {
                out.insert(k, kana);
            }
        }
    }
    out
}

/// 文節の中の 1 かたまり。
enum PhrasePart {
    /// 書かれたかな (発音で突き合わせる)。
    Kana(Vec<char>),
    /// 漢字 (1 字以上の何とでも合う。中身は分かっている読みの字数 = 最初に試す長さ)。
    Kanji(usize),
}

/// `parts[k..]` を発音 `heard[pos..]` に余りなく割り当て、各かたまりの始まりを `at` に入れる。`dead` は
/// 合わないと分かった `(k, pos)` (同じ所を何度も試さない)。
fn match_phrase(
    parts: &[PhrasePart],
    heard: &[char],
    k: usize,
    pos: usize,
    at: &mut [usize],
    dead: &mut std::collections::HashSet<(usize, usize)>,
) -> bool {
    let Some(part) = parts.get(k) else { return pos == heard.len() };
    if dead.contains(&(k, pos)) {
        return false;
    }
    at[k] = pos;
    let rest = heard.len() - pos;
    let ok = match part {
        PhrasePart::Kana(w) => {
            w.len() <= rest
                && w.iter().zip(&heard[pos..]).all(|(&w, &h)| same_sound(h, w))
                && match_phrase(parts, heard, k + 1, pos + w.len(), at, dead)
        }
        PhrasePart::Kanji(known) => {
            let mut lens: Vec<usize> = (1..=rest).collect();
            lens.sort_by_key(|n| n.abs_diff(*known));
            lens.into_iter().any(|n| match_phrase(parts, heard, k + 1, pos + n, at, dead))
        }
    };
    if !ok {
        dead.insert((k, pos));
    }
    ok
}

/// ルビの無い漢字ごとに、VOICEVOX に聞く文 (最初に出た所の送り仮名つき。鍵の重複なし)。
fn reading_queries(text: &str) -> Vec<ReadingQuery> {
    let mut out: Vec<ReadingQuery> = Vec::new();
    for line in parse(text) {
        for (k, u) in line.units.iter().enumerate() {
            if u.kind != UnitKind::Kanji || u.ruby.is_some() {
                continue;
            }
            let surface = &text[u.base.clone()];
            if out.iter().any(|o| o.surface == surface) {
                continue;
            }
            let okurigana: String = line.units[k + 1..]
                .iter()
                // ルビを付けた `ー` は、読みが母音の字で返るので突き合わせられない。
                .take_while(|n| n.kind == UnitKind::Kana && !text[n.base.clone()].starts_with(is_prolonged))
                .map(|n| to_hiragana(&text[n.base.clone()]))
                .collect();
            out.push(ReadingQuery { surface: surface.to_string(), okurigana });
        }
    }
    out
}

/// 本文とノートの対応。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Alignment {
    /// 本文を割った行 ([`parse`] の結果。`MoraSlot::line` / `unit` はこれを指す)。
    pub lines: Vec<LyricLine>,
    /// 本文のモーラ (読みが分かったところまで、本文順)。
    pub slots: Vec<MoraSlot>,
    /// `(ノートの id, slots の位置)` (ノートの時刻順)。
    pub pairs: Vec<(u32, usize)>,
    /// 読みが分からずに止まったかたまり `(行, かたまり)`。
    pub unresolved: Option<(usize, usize)>,
    /// 対応するモーラの無いノート (本文が足りない / 読みで止まった先)。
    pub extra_notes: Vec<u32>,
    /// 対応するノートの無いモーラ (`slots` の位置)。
    pub extra_morae: Vec<usize>,
}

/// ノート 1 つが歌うもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sung<'a> {
    Kana(&'a str),
    /// 歌詞が足りない / 無い (「ら」と歌う)。
    NoLyric,
    /// 手前に読みの分からない漢字がある。読みが届くまで歌わない (届くと字が決まって、合成し直しになるため)。
    Waiting,
}

impl Alignment {
    /// ノートの id → 歌うもの。
    #[must_use]
    pub fn sung(&self) -> HashMap<u32, Sung<'_>> {
        let rest = if self.unresolved.is_some() { Sung::Waiting } else { Sung::NoLyric };
        let kana = self.pairs.iter().filter_map(|&(id, s)| Some((id, Sung::Kana(&self.slots.get(s)?.kana))));
        kana.chain(self.extra_notes.iter().map(|&id| (id, rest))).collect()
    }

    /// かたまり `(行, かたまり)` ごとに、そのモーラを受けたノートの id (ノートの時刻順)。
    /// カラオケの塗り (`lyric_karaoke`) とピアノロールの歌詞の帯が共通に使う。
    #[must_use]
    pub fn unit_notes(&self) -> BTreeMap<(usize, usize), Vec<u32>> {
        let mut out: BTreeMap<(usize, usize), Vec<u32>> = BTreeMap::new();
        for &(id, s) in &self.pairs {
            if let Some(slot) = self.slots.get(s) {
                out.entry((slot.line, slot.unit)).or_default().push(id);
            }
        }
        out
    }

    /// かたまり `(行, かたまり)` の本文の範囲。
    #[must_use]
    pub fn unit(&self, line: usize, unit: usize) -> Option<&LyricUnit> {
        self.lines.get(line)?.units.get(unit)
    }
}

/// 本文 `text` を割った `lines` の歌う音 (読みが分かったところまで) と、読みが分からずに止まったかたまり。
fn lay_out(
    text: &str,
    lines: &[LyricLine],
    readings: &BTreeMap<String, String>,
) -> (Vec<MoraSlot>, Option<(usize, usize)>) {
    let mut slots = Vec::new();
    for (line, l) in lines.iter().enumerate() {
        let spoken = spoken_kana(text, l, readings);
        for (unit, u) in l.units.iter().enumerate() {
            if let Some(kana) = spoken.get(&unit) {
                slots.push(MoraSlot { line, unit, mora_in_unit: 0, kana: (*kana).to_string() });
                continue;
            }
            let Some(morae) = unit_morae(text, u, readings) else {
                return (slots, Some((line, unit)));
            };
            for (mora_in_unit, kana) in morae.into_iter().enumerate() {
                slots.push(MoraSlot { line, unit, mora_in_unit, kana });
            }
        }
    }
    (slots, None)
}

/// 本文を当てる順のノート = 時刻順 (同時刻は音の高い順 = 主旋律が先)。
fn sung_order(notes: &[Note]) -> Vec<&Note> {
    let mut order: Vec<&Note> = notes.iter().collect();
    order.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat).then(b.pitch.cmp(&a.pitch)));
    order
}

/// 本文 `text` と `notes` を前から突き合わせる ([`sung_order`])。
#[must_use]
pub fn align(text: &str, readings: &BTreeMap<String, String>, notes: &[Note]) -> Alignment {
    let lines = parse(text);
    let (slots, unresolved) = lay_out(text, &lines, readings);
    let mut al = Alignment { lines, slots, unresolved, ..Alignment::default() };
    let order = sung_order(notes);
    for (k, n) in order.iter().enumerate() {
        if k < al.slots.len() {
            al.pairs.push((n.id, k));
        } else {
            al.extra_notes.push(n.id);
        }
    }
    al.extra_morae = (order.len()..al.slots.len()).collect();
    al
}

/// 1 つにまとめるクリップ (曲の順) の 1 つ: どの中身の、どの窓 (中身の拍) か。
#[derive(Debug, Clone, Copy)]
pub struct JoinPart<'a> {
    pub content_id: crate::model::ContentId,
    pub window: (f64, f64),
    pub content: &'a crate::model::MidiContent,
}

/// クリップをまとめた後の歌詞の本文と読みの表。本文は曲の順に行で続ける。同じ中身を重ならない窓で見ているクリップは、1 つを
/// 割った片なので本文は 1 回。窓が重なる写し (リンク・D) は同じ歌の繰り返し、中身が別なら字が同じでも別の歌なので、もう 1 回続ける。
#[must_use]
pub fn join_lyrics(parts: &[JoinPart<'_>]) -> (String, BTreeMap<String, String>) {
    let mut verses: Vec<(crate::model::ContentId, Vec<(f64, f64)>)> = Vec::new();
    let (mut text, mut readings) = (String::new(), BTreeMap::new());
    for part in parts.iter().filter(|p| !p.content.lyric_text.is_empty()) {
        let overlaps = |w: &(f64, f64)| crate::model::spans_overlap(*w, part.window);
        if let Some((_, windows)) = verses.iter_mut().rev().find(|(id, windows)| *id == part.content_id && !windows.iter().any(overlaps)) {
            windows.push(part.window);
            continue;
        }
        if !verses.is_empty() {
            text.push('\n');
        }
        text.push_str(&part.content.lyric_text);
        readings.extend(part.content.lyric_readings.clone());
        verses.push((part.content_id, vec![part.window]));
    }
    (text, readings)
}

/// 聞いた読み `(漢字など, かな)` のうち、本文がまだ知らないものを表に入れる。入れたら `true`。
pub fn add_readings(content: &mut crate::model::MidiContent, readings: &[(String, String)]) -> bool {
    let missing = missing_readings(&content.lyric_text, &content.lyric_readings);
    let new: Vec<_> = readings.iter().filter(|(surface, _)| missing.iter().any(|q| &q.surface == surface)).cloned().collect();
    let added = !new.is_empty();
    content.lyric_readings.extend(new);
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Clip, ClipContent, MidiContent, Song, Track};

    fn notes(n: usize) -> Vec<Note> {
        (0..n).map(|i| Note { id: i as u32 + 1, start_beat: i as f64, duration_beats: 1.0, pitch: 60, ..Note::default() }).collect()
    }

    fn readings(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(a, b)| ((*a).to_string(), (*b).to_string())).collect()
    }

    #[test]
    fn ルビと読みの表とメリスマでモーラが並ぶ() {
        let text = "雪降る 街(まち)ー\nきゃっと"; // 促音は直前と 1 モーラ (`split_into_morae` と同じ)
        let r = readings(&[("雪降", "ゆきふ")]);
        let al = align(text, &r, &notes(9));
        let kana: Vec<&str> = al.slots.iter().map(|s| s.kana.as_str()).collect();
        assert_eq!(kana, ["ゆ", "き", "ふ", "る", "ま", "ち", "ー", "きゃっ", "と"]);
        assert!(al.extra_notes.is_empty() && al.extra_morae.is_empty() && al.unresolved.is_none());
    }

    #[test]
    fn 読みが分からない漢字で止まり先を割り当てない() {
        let al = align("あ雪い", &BTreeMap::new(), &notes(3));
        assert_eq!(al.unresolved, Some((0, 1)));
        assert_eq!(al.pairs, [(1, 0)]);
        assert_eq!(al.extra_notes, [2, 3]);
        let q = missing_readings("あ雪い雪", &BTreeMap::new());
        assert_eq!(q.len(), 1);
        assert_eq!((q[0].text(), q[0].strip("ユキイ")), ("雪い".to_string(), "ゆき".to_string()));
        // 読みは発音どおりに返る: 助詞の「は」はワ、伸ばす音はー。送り仮名とは発音で突き合わせる。
        let q = missing_readings("温もりは", &BTreeMap::new());
        assert_eq!(q[0].strip("ヌクモリワ"), "ぬく");
        let q = missing_readings("通う", &BTreeMap::new());
        assert_eq!(q[0].strip("カヨー"), "かよ");
        // 送り仮名と合わなければ全体 (読みを削りすぎない)。
        let q = missing_readings("雪い", &BTreeMap::new());
        assert_eq!(q[0].strip("ユキガ"), "ゆきが");
    }

    /// 本文の歌うかな (ノートは足りている)。
    fn sung(text: &str, r: &BTreeMap<String, String>) -> String {
        align(text, r, &notes(40)).slots.iter().map(|s| s.kana.as_str()).collect()
    }

    /// 読みは実際に VOICEVOX が返したもの。
    #[test]
    fn 助詞と長音は発音どおりに歌う() {
        let r = readings(&[
            ("温", "ぬく"),
            ("温もりは", "ぬくもりわ"),
            ("はるははなやか", "はるわはなやか"),
            ("空", "そら"),
            ("空へ飛ぶ", "そらえとぶ"),
            ("飛", "と"),
            ("へや", "へや"),
            ("そうだよきみは", "そおだよきみわ"),
        ]);
        assert_eq!(sung("温もりは", &r), "ぬくもりわ");
        assert_eq!(sung("温(ぬく)もりはー", &r), "ぬくもりわー", "ルビと伸ばしがあっても同じ文節");
        assert_eq!(sung("はるははなやか へや", &r), "はるわはなやかへや");
        assert_eq!(sung("空へ飛ぶ", &r), "そらえとぶ");
        assert_eq!(sung("そうだよきみは", &r), "そおだよきみわ", "お段の長音も発音で");
        assert_eq!(sung("おもうままに", &readings(&[("おもうままに", "おもうままに")])), "おもうままに", "長音でない「う」はそのまま");
        assert_eq!(sung("温もりハ", &r), "ぬくもりハ", "カタカナは字のまま");
        // まだ聞いていない文節は字のままで、聞く対象に入る。
        assert_eq!(sung("きみは", &r), "きみは");
        let q = missing_readings("きみは 温もりは", &r);
        assert_eq!(q.iter().map(ReadingQuery::text).collect::<Vec<_>>(), ["きみは"]);
        assert_eq!(q[0].strip("キミワ"), "きみわ");
        // 読みの分からない漢字があっても、発音と突き合えば決まる。
        let line = &parse("今日は寒い")[0];
        let heard = readings(&[("今日は寒い", "きょおわさむい")]);
        assert_eq!(spoken_kana("今日は寒い", line, &heard).into_values().collect::<Vec<_>>(), ["わ"]);
    }

    #[test]
    fn 送り仮名の長音は発音で外す() {
        let q = missing_readings("行こう", &BTreeMap::new());
        assert_eq!(q[0].strip("イコオ"), "い");
        let q = missing_readings("君ねー(え)", &BTreeMap::new());
        assert_eq!((q[0].text().as_str(), q[0].strip("キミネ").as_str()), ("君ね", "きみ"), "ルビを付けたーは聞かない");
    }

    /// 読みの終わりが送り仮名と同じ音でも、読みは削られない。保存して 2 回開き直しても同じ。
    #[test]
    fn 送り仮名と同じ音で終わる読みも変わらない() {
        for (text, heard, reading) in [("川は", "カワワ", "かわ"), ("顔を", "カオオ", "かお"), ("太陽を", "タイヨオオ", "たいよお")] {
            let mut content = MidiContent { lyric_text: text.into(), notes: notes(5), next_note_id: 10, ..MidiContent::default() };
            for q in missing_readings(text, &BTreeMap::new()) {
                let heard = q.strip(heard);
                content.lyric_readings.insert(q.surface, heard);
            }
            let kanji = text.trim_end_matches(['は', 'を']);
            assert_eq!(content.lyric_readings[kanji], reading);
            let heard = sung(text, &content.lyric_readings);
            assert!(heard.starts_with(reading), "{text}: {heard}");
            let mut song = Song::default();
            let clip = Clip {
                id: 1,
                length_beats: 8.0,
                content_id: song.alloc_content(ClipContent::Midi(content.clone()), String::new()),
                ..Clip::default()
            };
            song.tracks = vec![Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Track::default() }];
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("a.daw");
            for _ in 0..2 {
                crate::project::save(&path, &song).expect("save");
                song = crate::project::load(&path).expect("load");
                let id = song.tracks[0].clips[0].content_id;
                let ClipContent::Midi(opened) = &song.clip_contents[&id] else { panic!("midi") };
                assert_eq!((&opened.lyric_text, &opened.lyric_readings), (&content.lyric_text, &content.lyric_readings), "{text}");
            }
        }
    }

    #[test]
    fn 余ったノートとモーラに印が付く() {
        let al = align("あいう", &BTreeMap::new(), &notes(2));
        assert_eq!(al.extra_morae, [2]);
        let al = align("あ", &BTreeMap::new(), &notes(2));
        assert_eq!(al.extra_notes, [2]);
        assert_eq!(al.sung(), HashMap::from([(1, Sung::Kana("あ")), (2, Sung::NoLyric)]));
    }

    /// かなの直後のルビは、音の数だけ手前のかなに付く。足りなければ、その前の漢字までまとめて受け持つ。ルビは書いたとおりに歌い、
    /// 字幕に出る字 (かたまりの元の字) には入らない。
    #[test]
    fn かなにもルビを振れる() {
        let r = readings(&[("迷", "まよ"), ("私", "わたし"), ("私は", "わたしわ"), ("は", "わ"), ("雪", "ゆき")]);
        let shown = |text: &str| {
            let units = parse(text).swap_remove(0).units;
            units.iter().filter(|u| u.kind != UnitKind::Skip).map(|u| text[u.base.clone()].to_string()).collect::<Vec<_>>().join("|")
        };
        for (text, kana, units) in [
            ("迷う(お)", "まよお", "迷|う"),
            ("私は（わ）", "わたしわ", "私|は"),
            ("私は(は)", "わたしは", "私|は"),
            ("そうだよ(そおだよ)", "そおだよ", "そ|う|だ|よ"),
            ("迷う(まよお)", "まよお", "迷う"),
            ("さ迷う(まよお)ー", "さまよおー", "さ|迷う|ー"),
            ("あい(あいう)", "あいう", "あい"),
            ("迷(まよ)う(おお)", "まよおお", "迷|う"),
            ("らー(あ)", "らあ", "ら|ー"),
            ("きょう(きょお)は(ハ)", "きょおハ", "きょ|う|は"),
            ("雪(ハ)", "ハ", "雪"),
            // 句読点と空白の手前までは戻らない。
            ("ねえ、きみ(おまえさん)", "ねえおまえさん", "ね|え|きみ"),
            ("あ い(いいい)", "あいいい", "あ|い"),
            ("ら(ら〜)", "らー", "ら"),
            // 空白を挟んだ括弧と、かなでない括弧は、ルビではなく歌う字。
            ("ら (らら)", "ららら", "ら|ら|ら"),
            ("ら(雪)", "らゆき", "ら|雪"),
            ("ら()ら", "らら", "ら|ら"),
        ] {
            assert_eq!((sung(text, &r).as_str(), shown(text).as_str()), (kana, units), "{text}");
        }
        // 送り仮名のルビは、漢字の読みを聞く文にも、発音を聞く文にも入らない。
        assert_eq!(missing_readings("迷う(お)", &BTreeMap::new()).iter().map(ReadingQuery::text).collect::<Vec<_>>(), ["迷う"]);
        assert_eq!(missing_readings("きみは(わ)", &BTreeMap::new()), []);
        assert_eq!(sung("ねー(え)きみは", &readings(&[("ねきみは", "ねきみわ")])), "ねえきみわ");
    }
}
