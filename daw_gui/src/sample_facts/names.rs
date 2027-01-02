//! 名前とフォルダ名から分かること。

use super::{Facts, Key, Shape, Tag, TagSet};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NameFacts {
    pub tags: TagSet,
    pub shape: Option<Shape>,
    /// 「128bpm」のように書いてある BPM。
    pub bpm: Option<f32>,
    /// BPM かもしれない、ただの数字 (名前に近い順)。
    pub bpm_maybe: [Option<f32>; 3],
    /// 「Am」「F#」「Ebmaj」。
    pub key: Option<Key>,
    /// 音名かもしれない 1 文字 (「A」「C1」)。
    pub key_maybe: Option<Key>,
}

/// 種類を表す語。複数形の s は [`word_is`] が見る。
const WORDS: &[(&str, Tag)] = &[
    ("kick", Tag::Kick),
    ("bd", Tag::Kick),
    ("bassdrum", Tag::Kick),
    ("snare", Tag::Snare),
    ("snr", Tag::Snare),
    ("rim", Tag::Snare),
    ("rimshot", Tag::Snare),
    ("clap", Tag::Clap),
    ("snap", Tag::Clap),
    ("hat", Tag::Hat),
    ("hh", Tag::Hat),
    ("hihat", Tag::Hat),
    ("cymbal", Tag::Cymbal),
    ("crash", Tag::Cymbal),
    ("ride", Tag::Cymbal),
    ("tom", Tag::Tom),
    ("perc", Tag::Perc),
    ("percussion", Tag::Perc),
    ("conga", Tag::Perc),
    ("bongo", Tag::Perc),
    ("shaker", Tag::Perc),
    ("tambourine", Tag::Perc),
    ("tamb", Tag::Perc),
    ("cowbell", Tag::Perc),
    ("clave", Tag::Perc),
    ("triangle", Tag::Perc),
    ("timbale", Tag::Perc),
    ("djembe", Tag::Perc),
    ("tabla", Tag::Perc),
    ("drum", Tag::Drums),
    ("beat", Tag::Drums),
    ("break", Tag::Drums),
    ("breakbeat", Tag::Drums),
    ("amen", Tag::Drums),
    ("fill", Tag::Drums),
    ("bass", Tag::Bass),
    ("sub", Tag::Bass),
    ("808s", Tag::Bass),
    ("synth", Tag::Synth),
    ("lead", Tag::Synth),
    ("pluck", Tag::Synth),
    ("arp", Tag::Synth),
    ("stab", Tag::Synth),
    ("pad", Tag::Pad),
    ("atmosphere", Tag::Pad),
    ("ambience", Tag::Pad),
    ("ambient", Tag::Pad),
    ("drone", Tag::Pad),
    ("texture", Tag::Pad),
    ("piano", Tag::Keys),
    ("key", Tag::Keys),
    ("organ", Tag::Keys),
    ("rhodes", Tag::Keys),
    ("wurlitzer", Tag::Keys),
    ("clav", Tag::Keys),
    ("bell", Tag::Keys),
    ("guitar", Tag::Guitar),
    ("gtr", Tag::Guitar),
    ("string", Tag::Strings),
    ("violin", Tag::Strings),
    ("cello", Tag::Strings),
    ("orchestra", Tag::Strings),
    ("brass", Tag::Brass),
    ("sax", Tag::Brass),
    ("saxophone", Tag::Brass),
    ("trumpet", Tag::Brass),
    ("trombone", Tag::Brass),
    ("horn", Tag::Brass),
    ("flute", Tag::Brass),
    ("chord", Tag::Chord),
    ("vocal", Tag::Vocal),
    ("vox", Tag::Vocal),
    ("voice", Tag::Vocal),
    ("acapella", Tag::Vocal),
    ("choir", Tag::Vocal),
    ("adlib", Tag::Vocal),
    ("fx", Tag::Fx),
    ("sfx", Tag::Fx),
    ("effect", Tag::Fx),
    ("riser", Tag::Fx),
    ("uplifter", Tag::Fx),
    ("downlifter", Tag::Fx),
    ("impact", Tag::Fx),
    ("sweep", Tag::Fx),
    ("whoosh", Tag::Fx),
    ("noise", Tag::Fx),
    ("foley", Tag::Fx),
    ("キック", Tag::Kick),
    ("スネア", Tag::Snare),
    ("ハイハット", Tag::Hat),
    ("ベース", Tag::Bass),
    ("ギター", Tag::Guitar),
    ("ピアノ", Tag::Keys),
    ("声", Tag::Vocal),
    ("効果音", Tag::Fx),
];

/// BPM と読む数の範囲。
const BPM: std::ops::RangeInclusive<f32> = 50.0..=220.0;

/// `path` = 場所の名前からファイル名までの並び (`/` 区切り)。拡張子は無くてもよい。
#[must_use]
pub fn read(path: &str) -> NameFacts {
    let mut out = NameFacts::default();
    let mut maybe = Vec::new();
    for (up, part) in path.rsplit('/').enumerate() {
        let part = if up == 0 { part.rsplit_once('.').map_or(part, |(stem, _)| stem) } else { part };
        let words = words(part);
        // 近い名前が言っていることを、上のフォルダの名前で変えない。
        if out.tags.is_empty() {
            out.tags = tags(&words);
        }
        out.shape = out.shape.or_else(|| shape(&words));
        let tokens = tokens(part);
        let (sure, numbers) = tempo(&tokens);
        out.bpm = out.bpm.or(sure);
        // 上のフォルダほど、通し番号や製品名の数字が増える。
        if up <= 1 {
            maybe.extend(numbers);
        }
        // 調は、ファイルと、その入っているフォルダだけ (もっと上は複数の調を含む)。
        if up <= 1 {
            let (sure, letter) = key(&tokens);
            out.key = out.key.or(sure);
            out.key_maybe = out.key_maybe.or(letter);
        }
    }
    for (slot, bpm) in out.bpm_maybe.iter_mut().zip(maybe) {
        *slot = Some(bpm);
    }
    out
}

/// 検索語 1 つが、名前のほかに当たるもの。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Meaning {
    tags: TagSet,
    shape: Option<Shape>,
    bpm: Option<f32>,
    key: Option<Key>,
}

impl Meaning {
    /// `word` は小文字。「kick」「ループ」「128」「128bpm」「am」「f#m」。
    #[must_use]
    pub fn of(word: &str) -> Self {
        let words = [word.to_string()];
        let mut tags = tags(&words);
        Tag::ALL.into_iter().filter(|t| t.label() == word).for_each(|t| tags.add(t));
        let mut capital = word.to_string();
        if let Some(first) = capital.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        let (sure, maybe) = tempo(&[word]);
        Self {
            tags,
            shape: [Shape::Loop, Shape::OneShot].into_iter().find(|s| s.label() == word).or_else(|| shape(&words)),
            bpm: sure.or(maybe.first().copied()),
            key: key(&[&capital]).0,
        }
    }

    #[must_use]
    pub fn fits(&self, facts: &Facts) -> bool {
        self.tags.iter().any(|t| facts.tags.has(t))
            || self.shape.is_some() && self.shape == facts.shape
            || self.bpm.zip(facts.bpm).is_some_and(|(a, b)| (a - b).abs() < 0.5)
            || self.key.is_some() && self.key == facts.key
    }
}

/// 記号と、大文字小文字・数字の境目で切った小文字の語 (`JKN_CHat_11` → `jkn` `c` `hat` `11`)。
fn words(part: &str) -> Vec<String> {
    let chars: Vec<char> = part.chars().collect();
    let mut out = vec![String::new()];
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(i + 1);
        let cut = prev.is_some_and(|p| {
            (c.is_uppercase() && (p.is_lowercase() || p.is_uppercase() && next.is_some_and(|n| n.is_lowercase())))
                || c.is_ascii_digit() != p.is_ascii_digit()
        });
        if cut || !c.is_alphanumeric() {
            out.push(String::new());
        }
        if c.is_alphanumeric()
            && let Some(word) = out.last_mut()
        {
            word.extend(c.to_lowercase());
        }
    }
    out.retain(|w| !w.is_empty());
    out
}

fn word_is(word: &str, known: &str) -> bool {
    word == known || word.strip_suffix('s') == Some(known)
}

fn pair(words: &[String], a: &str, b: &str) -> bool {
    words.windows(2).any(|w| w[0] == a && word_is(&w[1], b))
}

fn tags(words: &[String]) -> TagSet {
    let mut out = TagSet::default();
    for word in words {
        for (known, tag) in WORDS {
            // 日本語は語の間が空かない。
            if word_is(word, known) || (!known.is_ascii() && word.contains(known)) {
                out.add(*tag);
            }
        }
    }
    if pair(words, "bass", "drum") {
        out = TagSet::default();
        out.add(Tag::Kick);
    }
    // 「Drum Loops/Kick Loop」の「ドラム」は、具体的な名前があれば要らない。
    let concrete = [Tag::Kick, Tag::Snare, Tag::Clap, Tag::Hat, Tag::Cymbal, Tag::Tom, Tag::Perc];
    if out.has(Tag::Drums) && concrete.iter().filter(|t| out.has(**t)).count() == 1 {
        out.0 &= !(1 << Tag::Drums as u32);
    }
    out
}

fn shape(words: &[String]) -> Option<Shape> {
    let has = |w: &str| words.iter().any(|x| word_is(x, w));
    let one_shot = pair(words, "one", "shot") || has("oneshot") || has("shot") || has("hit") || has("single");
    match (has("loop"), one_shot) {
        (true, false) => Some(Shape::Loop),
        (false, true) => Some(Shape::OneShot),
        _ => None,
    }
}

/// 記号で切った、もとのつづりの語 (`#` と `.` は残す)。
fn tokens(part: &str) -> Vec<&str> {
    part.split(|c: char| !(c.is_alphanumeric() || c == '#' || c == '♯' || c == '♭' || c == '.')).filter(|t| !t.is_empty()).collect()
}

/// 「128bpm」「bpm 128」「128 BPM」は確かな BPM、ほかの数字は候補。
fn tempo(tokens: &[&str]) -> (Option<f32>, Vec<f32>) {
    let number = |t: &str| t.parse::<f32>().ok().filter(|n| BPM.contains(n) && t.len() >= 2 && !t.starts_with('.'));
    let mut maybe = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let lower = token.to_ascii_lowercase();
        if let Some(n) = lower.strip_suffix("bpm").or_else(|| lower.strip_prefix("bpm")).and_then(number) {
            return (Some(n), maybe);
        }
        let beside = |j: Option<usize>| j.and_then(|j| tokens.get(j)).is_some_and(|t| t.eq_ignore_ascii_case("bpm"));
        if let Some(n) = number(token) {
            if beside(Some(i + 1)) || beside(i.checked_sub(1)) {
                return (Some(n), maybe);
            }
            maybe.push(n);
        }
    }
    (None, maybe)
}

/// 臨時記号か調の書いてあるものは確かな調、1 文字の音名 (と音の高さ) は候補。
fn key(tokens: &[&str]) -> (Option<Key>, Option<Key>) {
    let (mut sure, mut maybe) = (None, None);
    for (i, token) in tokens.iter().enumerate() {
        let Some((tonic, accidental, rest)) = tonic(token) else { continue };
        let mode = |s: &str| {
            let s = s.trim_end_matches(|c: char| c.is_ascii_digit());
            match s {
                "m" | "min" | "Min" | "MIN" | "minor" | "Minor" | "mi" => Some(true),
                "M" | "maj" | "Maj" | "MAJ" | "major" | "Major" => Some(false),
                _ => None,
            }
        };
        let digits = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
        let minor = mode(rest).or_else(|| if rest.is_empty() { tokens.get(i + 1).and_then(|next| mode(next)) } else { None });
        if minor.is_none() && !rest.is_empty() && !digits {
            continue;
        }
        let found = Key { tonic, minor };
        if minor.is_some() || accidental {
            // 後ろに書いてあるものほど調 (「Em_Vox_128_Am」の頭は名前のことがある)。調の付いたものを、音名だけより優先する。
            if minor.is_some() || sure.is_none_or(|k: Key| k.minor.is_none()) {
                sure = Some(found);
            }
        } else {
            maybe = Some(found);
        }
    }
    (sure, maybe)
}

/// 大文字の音名と臨時記号を頭から読む: (音, 臨時記号があるか, 残り)。
fn tonic(token: &str) -> Option<(u8, bool, &str)> {
    let mut chars = token.chars();
    let first = chars.next()?;
    // 小文字は、調と言い切れる形 (「a#min」「gmaj」) だけ。
    let spelled = chars.as_str().starts_with('#') || chars.as_str().ends_with("min") || chars.as_str().ends_with("maj");
    let base = match if spelled { first.to_ascii_uppercase() } else { first } {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest = chars.as_str();
    for (mark, by) in [("#", 1), ("♯", 1), ("b", 11), ("♭", 11)] {
        if let Some(rest) = rest.strip_prefix(mark) {
            return Some(((base + by) % 12, true, rest));
        }
    }
    Some((base, false, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags_of(path: &str) -> Vec<Tag> {
        read(path).tags.iter().collect()
    }

    #[test]
    fn real_names_read_as_people_mean_them() {
        assert_eq!(tags_of("Pack/Loops/Drums/JKN_CHat_11.wav"), [Tag::Hat]);
        assert_eq!(tags_of("SD_SEISMIC_DrumSamplePack/One Shots/Snare/SD_SEISMIC_fat.wav"), [Tag::Snare]);
        assert_eq!(tags_of("Pack/Bass Drum 3.wav"), [Tag::Kick]);
        assert_eq!(tags_of("素材/キック集/01.wav"), [Tag::Kick]);
        // 音色の名前の一部に種類の語が入っていても、語の途中では当たらない。
        assert!(tags_of("Pack/Keypad Tomorrow Bride.wav").is_empty());
        let shape = |p: &str| read(p).shape;
        assert_eq!(shape("Pack/One Shots/Kick 1.wav"), Some(Shape::OneShot));
        assert_eq!(shape("One Shots & More/Drum Loops/Kick 1.wav"), Some(Shape::Loop));
        assert_eq!(shape("Pack/Kick 1.wav"), None);
    }

    #[test]
    fn tempo_and_key_come_from_the_usual_spellings() {
        let key = |p: &str| read(p).key.map(Key::label);
        for (name, bpm, k) in [
            ("KSHMR_Hand_Clap_Loop_07_128BPM.wav", Some(128.0), None),
            ("Mocha Flute Melody 07 - 160bpm - Ebmin.mid", Some(160.0), Some("D#m")),
            ("03-FG2-17-105 BPM-D-S04.wav", Some(105.0), None),
            ("WA The Days 128BPM Cmin.wav", Some(128.0), Some("Cm")),
            ("PL_AP_04_funk_chords_stab_92_a#min.wav", None, Some("A#m")),
            ("LSCTMR_Frozen_Bass_Loop_02_98_EbMaj.wav", None, Some("D# maj")),
            ("ADSR_Kick_09 - D#m.wav", None, Some("D#m")),
            ("KSHMR Bass Shot 08 - (E).wav", None, None),
            ("Loop in D minor.wav", None, Some("Dm")),
        ] {
            assert_eq!((read(name).bpm, key(name).as_deref()), (bpm, k), "{name}");
        }
        assert_eq!(read("KSHMR Bass Shot 08 - (E).wav").key_maybe.map(Key::label).as_deref(), Some("E"));
        assert_eq!(read("JKN_120_Bbm_Lead_06.wav").bpm_maybe[0], Some(120.0));
    }
}
