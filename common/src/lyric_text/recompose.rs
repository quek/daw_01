//! ノートの並びが変わったときの、歌詞の本文の組み直し (`docs/plan_note_ownership.md` §3「ノートと一緒に運ぶもの」)。
//!
//! 本文とノートは**前から順に**対応するので、ノートを抜く・足す・順番を変えると、そこから後ろの字が全部ずれる。抜く・足すを
//! 別々に直さず、「置く前に、どのノートがどの字を歌っていたか」([`SungText`]) と「置いた後のノートの並び」から、本文を 1 回で
//! 組み直す ([`recompose`])。守る条件は 1 つ: **どのノートの歌う音も、置く前と同じ**。
//!
//! - 漢字は、その音が順にそろって続くときだけ漢字のまま。欠けたら残った音のかなにする。
//! - 空白・句読点・改行は、元の本文で続いていた字の間のものを残す。
//! - 助詞の「は」や漢字の読みは、文節が変わると読みの表 (`MidiContent::lyric_readings`) から引けなくなるので、**いま歌っている
//!   音**を新しい文節の読みとして書く (VOICEVOX へ聞き直すと、後から届いた読みで歌う音が変わる)。
//! - 組んだ本文を割り直し ([`super::lay_out`])、音の違う所だけ固い書き方 (漢字はルビ、それでも違えばかな。「は」はカタカナ) へ
//!   落とす。漢字どうしがくっついて別の語になる所も、ここでルビが付く。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use super::{
    Alignment, LyricUnit, UnitKind, align, is_kana, is_prolonged, lay_out, parse, phrases_to_hear, repair_readings,
    spoken_form, sung_order, to_hiragana,
};
use crate::model::{ContentId, MidiContent};
use crate::voicevox::{PROLONGED_SOUND_MARK, is_small_kana, split_into_morae};

/// 置く前の中身で、どのノートが本文のどの字を歌っていたか。
pub struct SungText<'a> {
    text: &'a str,
    al: Alignment,
    /// ノートの id → `al.slots` の位置。
    slots: HashMap<u32, usize>,
}

impl<'a> SungText<'a> {
    #[must_use]
    pub fn new(content: &'a MidiContent) -> Self {
        let al = align(&content.lyric_text, &content.lyric_readings, &content.notes);
        let slots = al.pairs.iter().copied().collect();
        Self { text: &content.lyric_text, al, slots }
    }

    fn unit(&self, slot: usize) -> Option<&LyricUnit> {
        let slot = self.al.slots.get(slot)?;
        self.al.unit(slot.line, slot.unit)
    }

    /// `slot` と `slot + 1` が同じかたまりか。
    fn joined(&self, slot: usize) -> bool {
        let at = |i: usize| self.al.slots.get(i).map(|s| (s.line, s.unit));
        at(slot).is_some() && at(slot) == at(slot + 1)
    }

    /// 本文の `from` から `to` までのうち、ノートを取る字を除いた残り (空白・句読点・改行)。字が抜けて空になった行は詰める。
    fn between(&self, from: usize, to: usize) -> String {
        let mut out = String::new();
        let mut at = from;
        let units = self.al.lines.iter().flat_map(|l| &l.units).filter(|u| u.kind != UnitKind::Skip);
        for range in units.map(|u| written_range(self.text, u)).filter(|r| r.start >= from && r.end <= to) {
            out.push_str(&self.text[at..range.start]);
            at = range.end;
        }
        let dropped = at != from;
        out.push_str(self.text.get(at..to).unwrap_or_default());
        match (out.find('\n'), out.rfind('\n')) {
            (Some(first), Some(last)) if dropped && first != last => out.replace_range(first..last, ""),
            _ => {}
        }
        out
    }
}

/// かたまり `u` の、本文での範囲 (ルビと括弧を含む)。
fn written_range(text: &str, u: &LyricUnit) -> Range<usize> {
    let close = |r: &Range<usize>| r.end + text[r.end..].chars().next().map_or(0, char::len_utf8);
    u.base.start..u.ruby.as_ref().map_or(u.base.end, close)
}

/// ノート 1 つが歌う音。
struct Sound {
    /// 元の本文の字 (中身と、`slots` の位置)。本文に無い音なら `None`。
    slot: Option<(ContentId, usize)>,
    /// 歌うかな (ひらがな)。
    kana: String,
    /// 本文に書くかな (元の本文に字が無いとき)。
    written: String,
}

/// 本文に続けて書く 1 かたまり。
struct Chunk {
    /// 歌う音の範囲。
    sounds: Range<usize>,
    /// 前に置く空白・句読点・改行。
    gap: String,
    /// 書き方。先のものほど元の本文に近く、後のものほど読みが動かない。
    forms: Vec<String>,
    level: usize,
    /// ルビの無い漢字。
    bare: bool,
}

impl Chunk {
    /// 隙間なく並ぶと、前の漢字と 1 つの語になってしまうか。
    fn joins(&self) -> bool {
        self.bare && self.level == 0 && self.gap.is_empty()
    }
}

/// 歌う音 `kana` を、読みの表に左右されない字で書く (発音で歌われるかなは、カタカナで固定する)。
fn fixed(kana: &str) -> &str {
    match kana {
        "は" => "ハ",
        "へ" => "ヘ",
        "う" => "ウ",
        _ => kana,
    }
}

/// 本文の無いノートの歌詞が歌う 1 音 (歌うときの解決 `voicevox::resolve_sing_lyric` と同じく、無ければ「ら」)。
fn sung_mora(lyric: Option<&str>) -> String {
    let lyric: String = lyric.unwrap_or_default().chars().filter(|c| !c.is_whitespace() && !c.is_control()).collect();
    if !lyric.is_empty() && lyric.chars().all(is_prolonged) {
        return PROLONGED_SOUND_MARK.to_string();
    }
    let mora = split_into_morae(&lyric).into_iter().find(|m| m.chars().all(is_kana));
    mora.unwrap_or_else(|| "ら".to_string())
}

/// `content` (id は `id`。ノートは置いた後、本文は置く前のもの) の本文を、いまのノートの並びに組み直す。`before` = 本文の
/// ある中身の、置く前の対応。`origins` = 足したノートの `(元の中身, 元の id)`。
pub fn recompose(
    id: ContentId,
    content: &mut MidiContent,
    before: &HashMap<ContentId, SungText<'_>>,
    origins: &HashMap<u32, (ContentId, u32)>,
) {
    let own = before.get(&id);
    let sounds = sounds_now(id, content, before, origins);
    let lettered = |s: &Sound| s.slot.is_some();
    if own.is_none() && !sounds.iter().any(lettered) {
        return;
    }
    let kept = |own: &SungText<'_>| {
        sounds.len() == own.al.slots.len() && sounds.iter().enumerate().all(|(i, s)| s.slot == Some((id, i)))
    };
    if own.is_some_and(kept) {
        return;
    }
    let mut chunks = chunks_of(&sounds, before);
    let tail = put_gaps(id, &sounds, &mut chunks, before);
    let heard: HashSet<String> = own.map(|o| phrases(o.text)).unwrap_or_default();
    // 音の違う最初のかたまりを 1 段固くするたびに組み直す。もう固くできなければ、原因は手前にある (前の漢字のルビとして
    // 読まれた、など)。段は有限なので必ず止まる。
    loop {
        let (text, ends) = written(&chunks, &tail);
        let mut readings = readings_for(&text, &sounds, &chunks, &content.lyric_readings, &heard);
        // 流し込みと曲の読み込みも、読みをこう直してから割る。
        repair_readings(&text, &mut readings);
        let wrong = misread(&text, &readings, &sounds, &chunks, &ends);
        let fix = wrong.and_then(|k| (0..=k).rev().find(|&k| chunks[k].level + 1 < chunks[k].forms.len()));
        let fix = fix.or_else(|| unheard(id, &text, &readings, &heard, &sounds, &chunks, &ends));
        if let Some(k) = fix {
            harden(&mut chunks, k);
            continue;
        }
        // 頭や終わりの字が抜けた後の空白と改行は残さない。字が残っていなければ、本文の無いクリップにする。
        let was = own.map_or("", |o| o.text);
        let text = if was.starts_with(char::is_whitespace) { &text[..] } else { text.trim_start() };
        let text = if was.ends_with(char::is_whitespace) { text } else { text.trim_end() };
        content.lyric_text = if parse(text).is_empty() { String::new() } else { text.to_string() };
        content.lyric_readings = readings;
        return;
    }
}

/// いまのノートの並びが歌う音。字を入れないノートからは後ろを切り、ノートの足りなかった字は後ろに残す。
fn sounds_now(
    id: ContentId,
    content: &MidiContent,
    before: &HashMap<ContentId, SungText<'_>>,
    origins: &HashMap<u32, (ContentId, u32)>,
) -> Vec<Sound> {
    let own = before.get(&id);
    let spare: HashSet<u32> = own.map(|o| o.al.extra_notes.iter().copied().collect()).unwrap_or_default();
    let of_slot = |from: ContentId, slot: usize| {
        let kana = before.get(&from)?.al.slots.get(slot)?.kana.clone();
        Some(Sound { slot: Some((from, slot)), written: kana.clone(), kana })
    };
    let notes = sung_order(&content.notes);
    let mut sounds: Vec<Sound> = Vec::with_capacity(notes.len());
    for n in &notes {
        let (from, note) = origins.get(&n.id).copied().unwrap_or((id, n.id));
        let slot = before.get(&from).and_then(|b| b.slots.get(&note)).copied();
        sounds.push(slot.and_then(|slot| of_slot(from, slot)).unwrap_or_else(|| {
            let written = sung_mora(n.lyric.as_deref());
            Sound { slot: None, kana: to_hiragana(&written), written }
        }));
    }
    // 本文が足りずに余っていたノート (読みの分からない漢字の先も) には、字を入れない。
    let after_own = sounds.iter().rposition(|s| s.slot.is_some_and(|(from, _)| from == id)).map_or(0, |i| i + 1);
    if let Some(cut) = (after_own..notes.len()).find(|&i| spare.contains(&notes[i].id)) {
        sounds.truncate(cut);
    }
    // 終わりに足した歌詞の無いノートは、残っている字があればそれを歌い、無ければ余ったノートのまま。
    while let Some(last) = sounds.len().checked_sub(1)
        && sounds[last].slot.is_none()
        && notes[last].lyric.is_none()
    {
        sounds.pop();
    }
    sounds.extend(own.into_iter().flat_map(|o| &o.al.extra_morae).filter_map(|&slot| of_slot(id, slot)));
    sounds
}

/// 歌う音を、本文に書くかたまりへ分ける。
fn chunks_of(sounds: &[Sound], before: &HashMap<ContentId, SungText<'_>>) -> Vec<Chunk> {
    let mut chunks = Vec::with_capacity(sounds.len());
    let mut i = 0;
    while let Some(sound) = sounds.get(i) {
        let mut len = 1;
        let mut bare = false;
        let mut forms = Vec::with_capacity(3);
        if let Some((from, slot)) = sound.slot
            && let Some(source) = before.get(&from)
            && let Some(unit) = source.unit(slot)
        {
            let whole = source.text[written_range(source.text, unit)].to_string();
            if unit.kind != UnitKind::Kanji {
                forms.push(whole);
            } else if source.al.slots[slot].mora_in_unit == 0 {
                let mut run = 1;
                while source.joined(slot + run - 1) && sounds.get(i + run).is_some_and(|s| s.slot == Some((from, slot + run))) {
                    run += 1;
                }
                if !source.joined(slot + run - 1) {
                    len = run;
                    bare = unit.ruby.is_none();
                    let reading: String = sounds[i..i + run].iter().map(|s| s.kana.as_str()).collect();
                    let ruby = format!("{}({reading})", &source.text[unit.base.clone()]);
                    forms.push(whole);
                    forms.push(ruby);
                }
            }
        }
        if forms.is_empty() {
            forms.push(sound.written.clone());
        }
        forms.push(sounds[i..i + len].iter().map(|s| fixed(&s.kana)).collect());
        forms.dedup();
        chunks.push(Chunk { sounds: i..i + len, gap: String::new(), forms, level: 0, bare });
        i += len;
    }
    chunks
}

/// 元の本文で順番どおりに続く字の間に、そこにあった空白・句読点・改行を戻す。戻り値は、`id` の本文の、最後の字より後ろ。
fn put_gaps(
    id: ContentId,
    sounds: &[Sound],
    chunks: &mut [Chunk],
    before: &HashMap<ContentId, SungText<'_>>,
) -> String {
    let mut by_source: BTreeMap<ContentId, Vec<(usize, usize)>> = BTreeMap::new();
    for (i, chunk) in chunks.iter().enumerate() {
        if let Some((from, slot)) = sounds[chunk.sounds.start].slot {
            by_source.entry(from).or_default().push((i, slot));
        }
    }
    by_source.entry(id).or_default();
    let mut tail = String::new();
    for (from, letters) in by_source {
        let Some(source) = before.get(&from) else { continue };
        // ほかの中身から来た字は、来た字どうしの間だけ。
        let mut end = (from == id).then_some(0);
        for (i, slot) in longest_rising(&letters) {
            let Some(range) = source.unit(slot).map(|u| written_range(source.text, u)) else { continue };
            if let Some(end) = end.filter(|end| *end <= range.start) {
                chunks[i].gap = source.between(end, range.start);
            }
            end = Some(range.end);
        }
        if from == id {
            let stop = source.al.unresolved.and_then(|(line, unit)| source.al.unit(line, unit));
            let stop = stop.map_or(source.text.len(), |u| u.base.start);
            tail = source.between(end.unwrap_or(0).min(stop), stop) + &source.text[stop..];
        }
    }
    tail
}

/// `(かたまり, 字の位置)` の並びから、字の位置が増えていくいちばん長い部分列。順番の入れ替わった字を除いた残り = 元のまま
/// 続いている字。
fn longest_rising(letters: &[(usize, usize)]) -> Vec<(usize, usize)> {
    // `ends[k]` = 長さ k + 1 の部分列のうち、終わりの位置がいちばん小さいものの添字。
    let mut ends: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = Vec::with_capacity(letters.len());
    for (i, &(_, slot)) in letters.iter().enumerate() {
        let k = ends.partition_point(|&e| letters[e].1 < slot);
        before.push(k.checked_sub(1).map(|k| ends[k]));
        if k == ends.len() { ends.push(i) } else { ends[k] = i }
    }
    let mut out: Vec<(usize, usize)> =
        std::iter::successors(ends.last().copied(), |&i| before[i]).map(|i| letters[i]).collect();
    out.reverse();
    out
}

/// かたまり `k` を 1 段固くする。後ろに漢字が隙間なく続いていれば、最後の 1 つを除いて一緒に固くする (1 つずつでは、残りが
/// また 1 つの語になるので、漢字の数だけ組み直すことになる)。
fn harden(chunks: &mut [Chunk], k: usize) {
    let mut at = k + 1;
    if chunks[k].bare && chunks[k].level == 0 {
        while chunks.get(at).is_some_and(Chunk::joins) && chunks.get(at + 1).is_some_and(Chunk::joins) {
            chunks[at].level += 1;
            at += 1;
        }
    }
    chunks[k].level += 1;
}

/// 読みの表に無く、これから聞く文節 (読みの分からない漢字を含む) に足した「は・へ・う」。読みが届くと歌う音が変わるので、
/// 固い書き方にする。元からあったものは、組み直す前と同じく、届いた読みで歌う。
fn unheard(
    id: ContentId,
    text: &str,
    readings: &BTreeMap<String, String>,
    heard: &HashSet<String>,
    sounds: &[Sound],
    chunks: &[Chunk],
    ends: &[usize],
) -> Option<usize> {
    let lines = parse(text);
    let mut asked = lines.iter().flat_map(|line| {
        let phrases = phrases_to_hear(text, line).into_iter();
        let phrases = phrases.filter(|(phrase, _)| !heard.contains(phrase) && !readings.contains_key(phrase));
        let bases = phrases.flat_map(|(_, units)| units).map(|unit| line.units[unit].base.clone());
        bases.filter(|base| spoken_form(&text[base.clone()]).is_some()).map(|base| base.start)
    });
    asked.find_map(|at| {
        let k = ends.partition_point(|&end| end <= at);
        let chunk = chunks.get(k)?;
        let added = sounds[chunk.sounds.start].slot.is_none_or(|(from, _)| from != id);
        (added && chunk.level + 1 < chunk.forms.len()).then_some(k)
    })
}

/// 本文 `text` を割り直して、歌う音が違う最初のかたまり。`ends` = かたまりごとの、本文での終わり。
fn misread(
    text: &str,
    readings: &BTreeMap<String, String>,
    sounds: &[Sound],
    chunks: &[Chunk],
    ends: &[usize],
) -> Option<usize> {
    let lines = parse(text);
    let (slots, stopped) = lay_out(text, &lines, readings);
    // 読みの分からない漢字があると、その文節の「は・へ・う」も字のまま読まれる。原因の漢字を先に直す。
    if let Some((line, unit)) = stopped {
        let k = ends.partition_point(|&end| end <= lines[line].units[unit].base.start);
        if k < chunks.len() {
            return Some(k);
        }
    }
    let mut slots = slots.iter().peekable();
    chunks.iter().zip(ends).position(|(chunk, &end)| {
        let mut want = sounds[chunk.sounds.clone()].iter();
        let mut same = true;
        while let Some(slot) = slots.next_if(|s| lines[s.line].units[s.unit].base.start < end) {
            same &= want.next().is_some_and(|s| s.kana == slot.kana);
        }
        !same || want.next().is_some()
    })
}

/// 組んだ本文と、かたまりごとの終わりの位置。
fn written(chunks: &[Chunk], tail: &str) -> (String, Vec<usize>) {
    let mut text = String::new();
    let mut ends = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let form = &chunk.forms[chunk.level];
        text.push_str(&chunk.gap);
        // 小書きのかなは、直前のかなと 1 音になる。
        if form.starts_with(is_small_kana) && text.chars().next_back().is_some_and(is_kana) {
            text.push(' ');
        }
        text.push_str(form);
        ends.push(text.len());
    }
    (text + tail, ends)
}

/// 本文 `text` の、発音を聞く文節 ([`phrases_to_hear`])。
fn phrases(text: &str) -> HashSet<String> {
    parse(text).iter().flat_map(|line| phrases_to_hear(text, line)).map(|(phrase, _)| phrase).collect()
}

/// `text` を `sounds` のとおりに読むための読みの表。もうある読みは変えない。まだ聞いていなかった文節 `heard` も足さない
/// (聞いた読みが後から届くのは、組み直す前と同じ)。
fn readings_for(
    text: &str,
    sounds: &[Sound],
    chunks: &[Chunk],
    now: &BTreeMap<String, String>,
    heard: &HashSet<String>,
) -> BTreeMap<String, String> {
    let sung = |range: Range<usize>| sounds[range].iter().map(|s| s.kana.as_str()).collect::<String>();
    let mut readings = now.clone();
    let lines = parse(text);
    for chunk in chunks.iter().filter(|c| c.level == 0 && c.forms.len() == 3) {
        let form = parse(&chunk.forms[0]);
        if let Some(unit) = form.first().and_then(|l| l.units.first()).filter(|u| u.ruby.is_none()) {
            readings.entry(chunk.forms[0][unit.base.clone()].to_string()).or_insert_with(|| sung(chunk.sounds.clone()));
        }
    }
    let (slots, _) = lay_out(text, &lines, &readings);
    for (li, line) in lines.iter().enumerate() {
        for (phrase, units) in phrases_to_hear(text, line) {
            if heard.contains(&phrase) || readings.contains_key(&phrase) {
                continue;
            }
            let of_unit = |unit: usize| {
                let start = slots.partition_point(|s| (s.line, s.unit) < (li, unit));
                let end = slots.partition_point(|s| (s.line, s.unit) <= (li, unit));
                (start < end && end <= sounds.len()).then(|| sung(start..end))
            };
            if let Some(reading) = units.into_iter().map(of_unit).collect::<Option<String>>() {
                readings.insert(phrase, reading);
            }
        }
    }
    readings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Note;

    const HERE: ContentId = 1;
    const THERE: ContentId = 2;

    /// 本文 `text` を、1 拍ずつ並んだノート (id は 1 から) に流し込んだ中身。
    fn sung(text: &str, readings: &[(&str, &str)], notes: u32) -> MidiContent {
        let note = |id: u32| Note { id, start_beat: f64::from(id), duration_beats: 1.0, pitch: 60, ..Note::default() };
        let mut content = MidiContent {
            notes: (1..=notes).map(note).collect(),
            next_note_id: 100,
            lyric_text: text.to_string(),
            lyric_readings: readings.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect(),
        };
        super::super::apply(&mut content);
        content
    }

    /// `here` のノートを、`order` の並びにする (正 = `here` の id、負 = `there` の id のノートが移ってくる、0 = 「ん」の
    /// ノートを新しく置く)。組み直した本文と、中身を返す。どのノートの歌う音も変わらないことを確かめる。
    fn arrange(here: &MidiContent, there: &MidiContent, order: &[i32]) -> MidiContent {
        let mut origins = HashMap::new();
        let mut after = here.clone();
        after.notes = order
            .iter()
            .enumerate()
            .map(|(i, &from)| {
                let find = |c: &MidiContent| c.notes.iter().find(|n| n.id == from.unsigned_abs()).expect("note").clone();
                let note = match from {
                    0 => Note { id: 200 + i as u32, lyric: Some("ん".into()), duration_beats: 1.0, pitch: 60, ..Note::default() },
                    1.. => find(here),
                    _ => {
                        origins.insert(100 + i as u32, (THERE, from.unsigned_abs()));
                        Note { id: 100 + i as u32, ..find(there) }
                    }
                };
                Note { start_beat: i as f64, ..note }
            })
            .collect();
        let texts = [(HERE, here), (THERE, there)].into_iter().filter(|(_, c)| !c.lyric_text.is_empty());
        let before: HashMap<ContentId, SungText<'_>> = texts.map(|(id, c)| (id, SungText::new(c))).collect();
        recompose(HERE, &mut after, &before, &origins);
        let mut flowed = after.clone();
        super::super::apply(&mut flowed);
        let lyrics = |c: &MidiContent| c.notes.iter().map(|n| n.lyric.clone()).collect::<Vec<_>>();
        assert_eq!(lyrics(&flowed), lyrics(&after), "「{}」を流し込んでも音が変わらない", after.lyric_text);
        assert!(super::super::missing_readings(&after.lyric_text, &after.lyric_readings).is_empty(), "聞き直さない: {}", after.lyric_text);
        after
    }

    #[test]
    fn 並びが変わっても_どのノートの歌う音も変わらない() {
        let snow = || sung("雪が、降る", &[("雪", "ゆき"), ("降", "ふ")], 5);
        let near = || sung("雪が降る", &[("雪", "ゆき"), ("降", "ふ")], 5);
        let sea = || sung("海は\n流れ", &[("海", "うみ"), ("海は", "うみわ"), ("流", "なが")], 6);
        let blank = || MidiContent::default();
        let cases = [
            ("並びが同じ", snow(), blank(), vec![1, 2, 3, 4, 5], "雪が、降る"),
            ("かなを抜く", snow(), blank(), vec![1, 2, 4, 5], "雪、降る"),
            ("漢字の間のかなを抜く", near(), blank(), vec![1, 2, 4, 5], "雪(ゆき)降る"),
            ("漢字の一部を抜く", near(), blank(), vec![2, 3, 4, 5], "きが降る"),
            ("漢字の途中へ入れる", near(), blank(), vec![1, 0, 2, 3, 4, 5], "ゆんきが降る"),
            ("漢字を丸ごと後ろへ", near(), blank(), vec![3, 4, 5, 1, 2], "が降る雪"),
            ("漢字の隣へ漢字を入れる", near(), sea(), vec![1, 2, -1, -2, 3, 4, 5], "雪(ゆき)海が降る"),
            ("助詞のある文節ごと移る", near(), sea(), vec![1, 2, 3, 4, 5, -1, -2, -3], "雪が降る海は"),
            ("助詞だけ移る", near(), sea(), vec![1, 2, -3, 3, 4, 5], "雪はが降る"),
            ("2 行が続きのまま移る", blank(), sea(), vec![-1, -2, -3, -4, -5, -6], "海は\n流れ"),
            ("行が丸ごと抜ける", sea(), blank(), vec![4, 5, 6], "流れ"),
            ("後ろの行が丸ごと抜ける", sea(), blank(), vec![1, 2, 3], "海は"),
            ("全部抜ける", sea(), blank(), vec![], ""),
            ("字の無いクリップどうし", blank(), blank(), vec![0], ""),
        ];
        for (what, here, there, order, want) in cases {
            assert_eq!(arrange(&here, &there, &order).lyric_text, want, "{what}");
        }
    }

    /// 移った先に、同じ漢字の別の読みや、同じ文節の別の発音がもうある。
    #[test]
    fn 読みがぶつかれば_漢字はルビ_かなはカタカナで固定する() {
        let here = sung("明日 きみは", &[("明日", "あす"), ("きみは", "きみわ")], 5);
        let there = sung("明日 きみは", &[("明日", "あした"), ("きみは", "きみは")], 6);
        let after = arrange(&here, &there, &[1, 2, -1, -2, -3, 3, 4, 5]);
        assert_eq!(after.lyric_text, "明日(あす)明日(あした) きみは");
        let after = arrange(&here, &there, &[1, 2, 3, 4, 5, -4, -5, -6]);
        assert_eq!(after.lyric_text, "明日 きみはきみは");
        let after = arrange(&here, &there, &[1, 2, -4, -5, -6]);
        assert_eq!(after.lyric_text, "明日きみは", "文節が違えば、読みを足すだけ");
        let lone = sung("きみは", &[("きみは", "きみは")], 3);
        let after = arrange(&here, &lone, &[-1, -2, -3]);
        assert_eq!(after.lyric_text, "きみハ");
    }

    /// 組んだ本文が別の読み方をされる所は、違いの出たかたまりを固くできなければ、手前の原因を固くする。
    #[test]
    fn 読み違えの原因が手前にあれば_そこを固くする() {
        let light = |text, notes| sung(text, &[("光", "ひかり")], notes);
        let short = || sung("光る", &[("光", "ひか")], 3);
        let here = light("光がふる", 6);
        assert_eq!(arrange(&here, &short(), &[1, 2, 3, 4, -1, -2, -3, 5, 6]).lyric_text, "光が光(ひか)るふる", "同じ漢字の短い読み");
        // 5 つ目のノートは余っていて、「ら」と歌う。
        let here = light("光が", 5);
        assert_eq!(arrange(&here, &short(), &[1, 2, 3, 4, -1, -2, 5]).lyric_text, "光が光(ひか)", "読みが長くて音が余る");
        let snow = sung("雪が(ゆき)ふる", &[("雪", "ゆき")], 7);
        assert_eq!(arrange(&snow, &MidiContent::default(), &[1, 2, 4, 5, 6, 7]).lyric_text, "雪(ゆき)(ゆき)ふる", "括弧の繰り返し");
        // 流し込むときに、送り仮名ごと入った読みと見なされて削られる形。
        let river = sung("川には いぬ", &[("川", "かわ"), ("川には", "かわにわ")], 6);
        assert_eq!(arrange(&river, &MidiContent::default(), &[1, 2, 4, 5, 6]).lyric_text, "川(かわ)は いぬ");
        let phrase = sung("私は雪が降る", &[("私", "わたし"), ("雪", "ゆき"), ("降", "ふ"), ("私は雪が降る", "わたしわゆきがふる")], 9);
        let kept = [1, 2, 3, 4, 5, 6, 8, 9];
        assert_eq!(arrange(&phrase, &MidiContent::default(), &kept).lyric_text, "私は雪(ゆき)降る", "助詞は崩さない");
        let run = sung("雪が海が空が山", &[("雪", "ゆき"), ("海", "うみ"), ("空", "そら"), ("山", "やま")], 11);
        let kanji = [1, 2, 4, 5, 7, 8, 10, 11];
        assert_eq!(arrange(&run, &MidiContent::default(), &kanji).lyric_text, "雪(ゆき)海(うみ)空(そら)山", "漢字が続く");
    }

    /// 本文の無いノートは、そのかなで入る。本文の足りない分のノートと、読みの分からない漢字の先には、字を入れない。
    #[test]
    fn 本文の無いノートと余ったノートの扱い() {
        let mut plain = sung("", &[], 2);
        plain.notes[0].lyric = Some("ど".into());
        plain.notes[1].lyric = Some("れ".into());
        let there = sung("雪", &[("雪", "ゆき")], 2);
        assert_eq!(arrange(&plain, &there, &[1, -1, -2, 2]).lyric_text, "ど雪れ", "先に居たノートのかなから本文を起こす");
        // 4 つ目のノートは余っている。
        let short = sung("あいう", &[], 4);
        assert_eq!(arrange(&short, &there, &[1, 3, 4]).lyric_text, "あう");
        // 字の残っている本文。
        let long = sung("あいうえお", &[], 3);
        assert_eq!(arrange(&long, &there, &[1, 3]).lyric_text, "あうえお");
        let unknown = MidiContent { lyric_text: "あ、い、雪".into(), ..sung("", &[], 4) };
        let mut after = unknown.clone();
        after.notes.remove(0);
        let before = HashMap::from([(HERE, SungText::new(&unknown))]);
        recompose(HERE, &mut after, &before, &HashMap::new());
        assert_eq!(after.lyric_text, "、い、雪", "読みの分からない漢字から先は、そのまま残る");
        // 読みの分からない漢字の文節へ「は」と歌うノートを足す。後から届く読みで「わ」にならない。
        let unknown = MidiContent { lyric_text: "に光海".into(), ..sung("", &[], 1) };
        let ha = sung("は", &[("は", "は")], 1);
        let mut after = unknown.clone();
        after.notes.insert(0, Note { id: 100, start_beat: 0.0, ..ha.notes[0].clone() });
        let before = HashMap::from([(HERE, SungText::new(&unknown)), (THERE, SungText::new(&ha))]);
        recompose(HERE, &mut after, &before, &HashMap::from([(100, (THERE, 1))]));
        assert_eq!(after.lyric_text, "ハに光海");
    }
}
