//! 歌詞の本文 (漢字かな交じり) とノートのかな歌詞の対応 (`docs/plan_daw_screen_mv.md` P5)。
//!
//! 本文 ([`crate::model::MidiContent::lyric_text`]) が表示の正本で、ノートの `lyric` (1 モーラのかな) は
//! 本文から流し込む。書式:
//!
//! - 1 行 = 1 フレーズ (空行は無視)。
//! - かなは 1 モーラずつノートへ (拗音は 1 モーラ — [`crate::voicevox::split_into_morae`])。
//! - 漢字 (かな以外の文字の並び) の読みは、直後のルビ `明日(あした)` / `明日（あした）` か、無ければ
//!   VOICEVOX の `/audio_query` で取った読み ([`crate::model::MidiContent::lyric_readings`])。
//! - `ー` はメリスマ (直前の母音を伸ばすノート)。
//! - 空白・句読点・括弧は表示だけでノートを取らない。
//! - 助詞の「は」「へ」は「わ」「え」、お段の長音の「う」(そうだよ) は「お」と、発音どおりに歌う。どれに当たるかは
//!   VOICEVOX の読みで決める ([`spoken_kana`])。字のまま歌わせたい所はカタカナ (ハ / ヘ / ウ) で書く。
//!
//! ノートとの対応は**前から順に** 1 モーラ = 1 ノート (時刻順)。読みが分からない漢字に当たったら
//! そこで止める (その先を勝手に割り当てない)。余ったモーラ / ノートは印として返す。

use std::collections::BTreeMap;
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
    /// 漢字などの並び (読みはルビか読みの表)。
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
            // 拗音・促音の小書きは直前と 1 モーラ (漢字の読みを割る `split_into_morae` と同じ規則)。
            let mut e = k + 1;
            while e < chars.len() && crate::voicevox::is_small_kana(chars[e].1) {
                e += 1;
            }
            units.push(LyricUnit { kind: UnitKind::Kana, base: pos..end_of(e), ruby: None });
            k = e;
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

fn is_prolonged(ch: char) -> bool {
    matches!(ch, 'ー' | 'ｰ' | '〜' | '～')
}

fn is_kana(ch: char) -> bool {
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

/// 1 モーラの置き場所 (どの行のどのかたまりの何モーラ目か) と、ノートへ流すかな。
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
    match u.kind {
        UnitKind::Skip => Some(Vec::new()),
        UnitKind::Melisma => Some(vec![crate::voicevox::PROLONGED_SOUND_MARK.to_string()]),
        UnitKind::Kana => Some(vec![to_hiragana(&text[u.base.clone()])]),
        UnitKind::Kanji => {
            let reading = match &u.ruby {
                Some(r) => to_hiragana(&text[r.clone()]),
                None => readings.get(&text[u.base.clone()])?.clone(),
            };
            Some(crate::voicevox::split_into_morae(&reading))
        }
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
fn spoken_form(base: &str) -> Option<(char, &'static str)> {
    match base {
        "は" => Some(('わ', "わ")),
        "へ" => Some(('え', "え")),
        "う" => Some(('お', "お")),
        _ => None,
    }
}

/// 行を空白・句読点で切った並びのうち [`spoken_form`] のあるかなを含むもの: `(VOICEVOX に聞く文 = 読みの表の鍵, かたまりの番号)`。
/// ルビは外して漢字のまま、`ー` は除いて聞く (発音は文の形で決まる)。
fn phrases_to_hear(text: &str, line: &LyricLine) -> Vec<(String, Vec<usize>)> {
    let ids: Vec<usize> = (0..line.units.len()).filter(|&k| line.units[k].kind != UnitKind::Melisma).collect();
    ids.split(|&k| line.units[k].kind == UnitKind::Skip)
        .filter(|run| run.iter().any(|&k| spoken_form(&text[line.units[k].base.clone()]).is_some()))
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
            if let Some((sound, kana)) = spoken_form(&text[line.units[k].base.clone()])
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
                .take_while(|n| n.kind == UnitKind::Kana)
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

impl Alignment {
    /// ノート `note_id` のモーラ。
    fn slot_of(&self, note_id: u32) -> Option<&MoraSlot> {
        self.pairs.iter().find(|(id, _)| *id == note_id).and_then(|(_, s)| self.slots.get(*s))
    }

    /// かたまり `(行, かたまり)` ごとに、そのモーラを受けたノートの id (ノートの時刻順)。
    /// カラオケの塗り (`lyric_karaoke`) とピアノロールの漢字が共通に使う。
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

/// 本文から流し込んだ結果、歌詞が変わるノート `(id, 新しい歌詞)`。
fn lyric_updates(al: &Alignment, notes: &[Note]) -> Vec<(u32, String)> {
    al.pairs
        .iter()
        .filter_map(|&(id, s)| {
            let kana = &al.slots.get(s)?.kana;
            let n = notes.iter().find(|n| n.id == id)?;
            (n.lyric.as_deref() != Some(kana.as_str())).then(|| (id, kana.clone()))
        })
        .collect()
}

/// 本文と読みの表から `content` のノートへ歌詞を流し込む。変えたら `true`。
pub fn apply(content: &mut crate::model::MidiContent) -> bool {
    if content.lyric_text.is_empty() {
        return false;
    }
    let al = align(&content.lyric_text, &content.lyric_readings, &content.notes);
    let updates = lyric_updates(&al, &content.notes);
    for (id, kana) in &updates {
        if let Some(n) = content.notes.iter_mut().find(|n| n.id == *id) {
            n.lyric = Some(kana.clone());
        }
    }
    !updates.is_empty()
}

/// ノートを足し引き・移動・分割した後 (`was` → `now`)、本文を変えずに、かなを前から流し直す。変えるのは、受け持つ字が変わった
/// ノートだけ (手で直したかなは、関係の無い編集では戻らない)。本文が足りずに余ったノートは、今のかなのまま。
pub fn reflow(was: &[Note], now: &mut crate::model::MidiContent) {
    let ids = |notes: &[Note]| sung_order(notes).iter().map(|n| n.id).collect::<Vec<_>>();
    let was = ids(was);
    if now.lyric_text.is_empty() || was == ids(&now.notes) {
        return;
    }
    let was: std::collections::HashMap<u32, usize> = was.into_iter().zip(0..).collect();
    let mut al = align(&now.lyric_text, &now.lyric_readings, &now.notes);
    al.pairs.retain(|(id, slot)| was.get(id) != Some(slot));
    write_kana(&al, &mut now.notes);
}

/// 対応 `al` のとおりに、ノートへかなを書く。
fn write_kana(al: &Alignment, notes: &mut [Note]) {
    let mut updates: std::collections::HashMap<u32, String> = lyric_updates(al, notes).into_iter().collect();
    for n in notes {
        if let Some(kana) = updates.remove(&n.id) {
            n.lyric = Some(kana);
        }
    }
}

/// 1 つにまとめるクリップ (曲の順) の 1 つ: どの中身の、どの窓 (中身の拍) か。
#[derive(Debug, Clone, Copy)]
pub struct JoinPart<'a> {
    pub content_id: crate::model::ContentId,
    pub window: (f64, f64),
    pub content: &'a crate::model::MidiContent,
}

/// クリップをまとめた後の歌詞の本文と読みの表 ([`JoinedLyrics::of`])。
#[derive(Debug, Clone, Default)]
pub struct JoinedLyrics {
    text: String,
    readings: BTreeMap<String, String>,
    /// まとめる前に受け持っていた字 `(まとめた本文の中の位置, かな)`。鍵は `(parts の番号, ノートの id)`。
    was: std::collections::HashMap<(usize, u32), (usize, String)>,
}

impl JoinedLyrics {
    /// 本文を曲の順に行で続ける。同じ中身を重ならない窓で見ているクリップは、1 つを割った片なので本文は 1 回。窓が重なる写し
    /// (リンク・D) は同じ歌の繰り返し、中身が別なら字が同じでも別の歌なので、もう 1 回続ける。
    #[must_use]
    pub fn of(parts: &[JoinPart<'_>]) -> Self {
        /// 本文 1 回分と、その中で最初の字がまとめた本文の何番目か。
        struct Verse {
            content_id: crate::model::ContentId,
            windows: Vec<(f64, f64)>,
            first: usize,
        }
        let sung = || parts.iter().enumerate().filter(|(_, p)| !p.content.lyric_text.is_empty());
        let mut out = Self { readings: sung().flat_map(|(_, p)| p.content.lyric_readings.clone()).collect(), ..Self::default() };
        let mut verses: Vec<Verse> = Vec::new();
        let mut next = 0;
        for (i, part) in sung() {
            let text = &part.content.lyric_text;
            let rest = |v: &&mut Verse| {
                v.content_id == part.content_id && !v.windows.iter().any(|w| crate::model::spans_overlap(*w, part.window))
            };
            let first = if let Some(verse) = verses.iter_mut().rev().find(rest) {
                verse.windows.push(part.window);
                verse.first
            } else {
                if !verses.is_empty() {
                    out.text.push('\n');
                }
                out.text.push_str(text);
                let first = next;
                next += lay_out(text, &parse(text), &out.readings).0.len();
                verses.push(Verse { content_id: part.content_id, windows: vec![part.window], first });
                first
            };
            let al = align(text, &part.content.lyric_readings, &part.content.notes);
            out.was.extend(al.pairs.iter().map(|&(id, k)| ((i, id), (first + k, al.slots[k].kana.clone()))));
        }
        out
    }

    /// まとめた中身 `content` に本文を入れて、かなを前から流し直す。`from` はノートの、まとめる前の `(parts の番号, id)`。
    /// 受け持つ字の変わらないノートのかなは変えない ([`reflow`] と同じ)。
    pub fn flow_into(self, content: &mut crate::model::MidiContent, from: impl Fn(u32) -> Option<(usize, u32)>) {
        (content.lyric_text, content.lyric_readings) = (self.text, self.readings);
        let mut al = align(&content.lyric_text, &content.lyric_readings, &content.notes);
        let slots = &al.slots;
        al.pairs.retain(|&(id, k)| {
            let was = from(id).and_then(|key| self.was.get(&key));
            was.is_none_or(|(at, kana)| *at != k || *kana != slots[k].kana)
        });
        write_kana(&al, &mut content.notes);
    }
}

/// 聞いた読み `(漢字など, かな)` のうち、本文がまだ知らないものを表に入れて流し込む。かなを変えるのは、その読みで受け持つ字が
/// 変わった (分かった) ノートだけ ([`reflow`] と同じく、手で直したかなは戻らない)。`keep_written` なら、そのうち本文から流した
/// のでないかな (読みを待つ間に手で入れたかななど) が入っているノートも変えない。表に入れたら `true`。
pub fn add_readings(content: &mut crate::model::MidiContent, readings: &[(String, String)], keep_written: bool) -> bool {
    let missing = missing_readings(&content.lyric_text, &content.lyric_readings);
    let new: Vec<_> = readings.iter().filter(|(surface, _)| missing.iter().any(|q| &q.surface == surface)).cloned().collect();
    if new.is_empty() {
        return false;
    }
    let was = align(&content.lyric_text, &content.lyric_readings, &content.notes);
    content.lyric_readings.extend(new);
    let from_text = |&(id, k): &(u32, usize)| {
        let kana = content.notes.iter().find(|n| n.id == id).and_then(|n| n.lyric.as_deref()).unwrap_or_default();
        kana.is_empty() || was.slots.get(k).is_some_and(|s| s.kana == kana)
    };
    let mut al = changed_slots(&was, content);
    al.pairs.retain(|pair| !keep_written || from_text(pair));
    write_kana(&al, &mut content.notes);
    true
}

/// 本文を `text` に替えて流し込む。かなを変えるのは、受け持つ字が変わったノートだけ ([`reflow`] と同じ)。本文が変わらなければ
/// 何もせず `false`。
pub fn set_text(content: &mut crate::model::MidiContent, text: String) -> bool {
    if content.lyric_text == text {
        return false;
    }
    let was = align(&content.lyric_text, &content.lyric_readings, &content.notes);
    content.lyric_text = text;
    reflow_slots(&was, content);
    true
}

/// ノートはそのままで本文か読みの表を変えた後 (前の対応 `was`)、受け持つ字が変わったノートだけにかなを書く。
fn reflow_slots(was: &Alignment, now: &mut crate::model::MidiContent) {
    write_kana(&changed_slots(was, now), &mut now.notes);
}

/// ノートはそのままで本文か読みの表を変えた後 (前の対応 `was`) の、受け持つ字が変わったノートの対応。
fn changed_slots(was: &Alignment, now: &crate::model::MidiContent) -> Alignment {
    let mut al = align(&now.lyric_text, &now.lyric_readings, &now.notes);
    // ノートは同じなので、n 番目のノートはどちらでも n 番目の字を受け持つ。
    let slots = &al.slots;
    al.pairs.retain(|&(_, k)| was.slots.get(k).map(|s| &s.kana) != slots.get(k).map(|s| &s.kana));
    al
}

/// ノートの歌詞を `(id, 歌詞)` で直したときに、本文へ書き戻す (本文が空なら何もしない)。書き戻せない
/// ノート (対応が無い) は本文を変えない。本文を変えたら `true`。
pub fn write_back_all(content: &mut crate::model::MidiContent, edits: &[(u32, String)]) -> bool {
    let mut changed = false;
    for (id, kana) in edits {
        if content.lyric_text.is_empty() {
            break;
        }
        // 本文を書き換えるとモーラの並びが変わりうるので 1 件ずつ対応を取り直す。
        let al = align(&content.lyric_text, &content.lyric_readings, &content.notes);
        if let Some(text) = write_back(&content.lyric_text, &content.lyric_readings, &al, *id, kana)
            && text != content.lyric_text
        {
            content.lyric_text = text;
            // 直した字で、隣の「う」「は」「へ」の歌い方も変わりうる (『そうだ』→『かうだ』)。
            reflow_slots(&al, content);
            changed = true;
        }
    }
    changed
}

/// ノートのかなを直接直したとき、本文をどう書き換えるか。かなのかたまりは本文のかなを、漢字の読みの
/// 一部はルビを書き換える (ルビが無ければ今の読みでルビを付けてから)。対応の無いノート・かなが変わって
/// いない・1 モーラでない (本文に書くとモーラの数がずれて後ろのノートが全部ずれる) なら `None`。
fn write_back(text: &str, readings: &BTreeMap<String, String>, al: &Alignment, note_id: u32, kana: &str) -> Option<String> {
    let slot = al.slot_of(note_id)?;
    let kana = to_hiragana(kana);
    if kana == slot.kana || crate::voicevox::split_into_morae(&kana).len() != 1 {
        return None;
    }
    let u = al.unit(slot.line, slot.unit)?;
    let mut out = text.to_string();
    match u.kind {
        // 発音で歌っているかなを字のままに直したら、カタカナで書いて固定する。
        UnitKind::Kana if kana == text[u.base.clone()] => {
            let fixed = match kana.as_str() {
                "は" => "ハ",
                "へ" => "ヘ",
                _ => "ウ",
            };
            out.replace_range(u.base.clone(), fixed);
        }
        UnitKind::Kana | UnitKind::Melisma => out.replace_range(u.base.clone(), &kana),
        UnitKind::Kanji => {
            let mut morae = unit_morae(text, u, readings)?;
            *morae.get_mut(slot.mora_in_unit)? = kana;
            let reading: String = morae.concat();
            match &u.ruby {
                Some(r) => out.replace_range(r.clone(), &reading),
                None => out.insert_str(u.base.end, &format!("({reading})")),
            }
        }
        UnitKind::Skip => return None,
    }
    Some(out)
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
    fn 変えていないかなと_2_モーラ以上のかなは本文へ書き戻さない() {
        let r = readings(&[("明日", "あした")]);
        let al = align("明日ハレ", &r, &notes(5));
        assert_eq!(write_back("明日ハレ", &r, &al, 1, "あ"), None, "同じかな (ルビを付けない)");
        assert_eq!(write_back("明日ハレ", &r, &al, 5, "レ"), None, "カタカナのまま同じ");
        assert_eq!(write_back("明日ハレ", &r, &al, 5, "ゆき"), None, "2 モーラ");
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

    /// 本文を流し込んだかな (ノートは足りている)。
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
        assert_eq!(sung("温もりハ", &r), "ぬくもりは", "カタカナは字のまま");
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
    fn 助詞のわをはに直すとカタカナで固定される() {
        let r = readings(&[("きみは", "きみわ")]);
        let al = align("きみは", &r, &notes(3));
        assert_eq!(write_back("きみは", &r, &al, 3, "わ"), None);
        assert_eq!(write_back("きみは", &r, &al, 3, "は").as_deref(), Some("きみハ"));
    }

    #[test]
    fn 送り仮名の長音は発音で外す() {
        let q = missing_readings("行こう", &BTreeMap::new());
        assert_eq!(q[0].strip("イコオ"), "い");
    }

    /// 読みの終わりが送り仮名と同じ音でも、読みは削られない。届いた読みを流し込んでも、保存して 2 回開き直しても同じ。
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
            apply(&mut content);
            let sung: String = content.notes.iter().filter_map(|n| n.lyric.as_deref()).collect();
            assert!(sung.starts_with(reading), "{text}: {sung}");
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
                let lyrics = |c: &MidiContent| c.notes.iter().map(|n| n.lyric.clone()).collect::<Vec<_>>();
                assert_eq!((&opened.lyric_readings, lyrics(opened)), (&content.lyric_readings, lyrics(&content)), "{text}");
            }
        }
    }

    #[test]
    fn かなを直すと本文へ_漢字の読みはルビへ書き戻す() {
        let r = readings(&[("明日", "あした")]);
        let text = "明日はれ";
        let al = align(text, &r, &notes(5));
        // 「は」(4 番目のノート) を「が」に。
        assert_eq!(write_back(text, &r, &al, 4, "が").as_deref(), Some("明日がれ"));
        // 「し」(2 番目) を「す」に → ルビが付く。
        assert_eq!(write_back(text, &r, &al, 2, "す").as_deref(), Some("明日(あすた)はれ"));
        let text2 = "明日(あした)";
        let al2 = align(text2, &r, &notes(3));
        assert_eq!(write_back(text2, &r, &al2, 3, "だ").as_deref(), Some("明日(あしだ)"));
    }

    #[test]
    fn 余ったノートとモーラに印が付く() {
        let al = align("あいう", &BTreeMap::new(), &notes(2));
        assert_eq!(al.extra_morae, [2]);
        let al = align("あ", &BTreeMap::new(), &notes(2));
        assert_eq!(al.extra_notes, [2]);
        let mut ns = notes(2);
        ns[0].lyric = Some("あ".into());
        assert_eq!(lyric_updates(&align("あい", &BTreeMap::new(), &ns), &ns), [(2, "い".to_string())]);
    }
}
