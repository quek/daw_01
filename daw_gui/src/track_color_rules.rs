//! トラック名から自動で付ける色の表 (`docs/plan_track_clip_color.md`「名前から自動で色を付ける」)。
//!
//! 曲ではなく「この人の作業のしかた」なので `app_config.json` に持つ。決まった色は曲に書かず、描くたびに
//! 名前から導く ([`crate::view::track_color::effective_track_color`])。

use common::lyric_text::to_hiragana;
use serde::{Deserialize, Serialize};

use crate::view::track_color::PALETTE;

/// 1 行分: どれかの語が名前にあれば、この色。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorRule {
    /// 探す語 (`、` か `,` で区切る)。
    pub words: String,
    pub color: [f32; 3],
}

/// 表の 1 行。`id` は開いている間だけの番号 (並べ替えても同じ行を指す)。
#[derive(Debug, Clone)]
pub struct RuleRow {
    pub id: u32,
    pub rule: ColorRule,
    /// `rule.words` を区切って [`fold`] したもの。
    folded: Vec<Vec<char>>,
}

/// 名前から色を決める表。上の行ほど優先する。
#[derive(Debug, Clone)]
pub struct TrackColorRules {
    pub enabled: bool,
    rows: Vec<RuleRow>,
    next_id: u32,
}

impl TrackColorRules {
    /// `saved` = `app_config.json` の表 (`None` = 変えていない = はじめの表)。
    #[must_use]
    pub fn new(enabled: bool, saved: Option<Vec<ColorRule>>) -> Self {
        let mut out = Self { enabled, rows: Vec::new(), next_id: 1 };
        for rule in saved.unwrap_or_else(builtin) {
            out.push(rule);
        }
        out
    }

    /// 保存する形。はじめの表のままなら `None` (はじめの表を後の版で直したとき、変えていない人にも届く)。
    #[must_use]
    pub fn to_saved(&self) -> Option<Vec<ColorRule>> {
        let rules: Vec<ColorRule> = self.rows.iter().map(|r| r.rule.clone()).collect();
        (rules != builtin()).then_some(rules)
    }

    #[must_use]
    pub fn rows(&self) -> &[RuleRow] {
        &self.rows
    }

    /// トラック名 `name` に当たる最初の行の色。切っている / 名前が無い / どれにも当たらなければ `None`。
    #[must_use]
    pub fn color_for(&self, name: &str) -> Option<[f32; 3]> {
        if !self.enabled || name.is_empty() {
            return None;
        }
        let name = Name::new(name);
        self.rows.iter().find(|r| r.folded.iter().any(|w| name.has(w))).map(|r| r.rule.color)
    }

    /// 一番下に 1 行足す。
    pub fn push(&mut self, rule: ColorRule) {
        let folded = split_words(&rule.words);
        self.rows.push(RuleRow { id: self.next_id, rule, folded });
        self.next_id += 1;
    }

    pub fn set_words(&mut self, id: u32, words: String) {
        if let Some(r) = self.rows.iter_mut().find(|r| r.id == id) {
            r.folded = split_words(&words);
            r.rule.words = words;
        }
    }

    pub fn set_color(&mut self, id: u32, color: [f32; 3]) {
        if let Some(r) = self.rows.iter_mut().find(|r| r.id == id) {
            r.rule.color = color;
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.rows.retain(|r| r.id != id);
    }

    /// 行 `id` を、いまの `before` 行目の直前へ動かす (行数なら末尾)。
    pub fn move_before(&mut self, id: u32, before: usize) {
        if let Some(from) = self.rows.iter().position(|r| r.id == id) {
            let row = self.rows.remove(from);
            let to = before - usize::from(from < before);
            self.rows.insert(to.min(self.rows.len()), row);
        }
    }

    /// はじめの表に戻す (入 / 切はそのまま)。
    pub fn reset(&mut self) {
        *self = Self::new(self.enabled, None);
    }
}

fn split_words(words: &str) -> Vec<Vec<char>> {
    words
        .split([',', '、', '，'])
        .map(|w| fold(w.trim()).map(|c| c.to_ascii_lowercase()).collect::<Vec<_>>())
        .filter(|w| !w.is_empty())
        .collect()
}

/// カタカナをひらがなに、全角の英数字を半角にそろえる (大文字と小文字は残す)。
fn fold(s: &str) -> impl Iterator<Item = char> {
    to_hiragana(s).chars().collect::<Vec<_>>().into_iter().map(|c| match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        _ => c,
    })
}

/// 探される側の名前。
struct Name {
    chars: Vec<char>,
    /// 各文字の直前 (と末尾) が英単語の切れ目か。英字が続く所だけが切れ目でない (`LeadVox` は Lead と Vox に切る)。
    breaks: Vec<bool>,
}

impl Name {
    fn new(name: &str) -> Self {
        let chars: Vec<char> = fold(name).collect();
        let letter = |i: usize| chars.get(i).is_some_and(char::is_ascii_alphabetic);
        let upper = |i: usize| chars.get(i).is_some_and(char::is_ascii_uppercase);
        let lower = |i: usize| letter(i) && !upper(i);
        let breaks = (0..=chars.len())
            .map(|i| i == 0 || !letter(i - 1) || !letter(i) || (upper(i) && (lower(i - 1) || lower(i + 1))))
            .collect();
        Self { chars: chars.iter().map(char::to_ascii_lowercase).collect(), breaks }
    }

    /// 語 `word` があるか。英字の端は単語の切れ目に合うときだけ (`hat` は `that` に当たらない。複数形の s は
    /// 付いていてよい)。日本語は名前のどこにあってもよい。
    fn has(&self, word: &[char]) -> bool {
        let edge = |i: usize, c: Option<&char>| !c.is_some_and(char::is_ascii_alphabetic) || self.breaks[i];
        self.chars.windows(word.len()).enumerate().any(|(i, at)| {
            let end = i + word.len();
            let plural = self.chars.get(end) == Some(&'s') && self.breaks[end + 1];
            at == word && edge(i, word.first()) && (edge(end, word.last()) || plural)
        })
    }
}

/// はじめの表。紛らわしい語は上の行で先に受ける (「歌詞」と「オフボーカル」は「歌」「ボーカル」より、「バスドラ」は
/// 「ベース」より、「ハープシコード」は「ハープ」より上)。
fn builtin() -> Vec<ColorRule> {
    [
        (15, "歌詞、字幕、映像、動画、立ち絵、lyric、subtitle、video、movie"),
        (14, "オフボーカル、オフヴォーカル、カラオケ、オケ、インスト、off vocal、off_vocal、off vo、inst、instrumental"),
        (13, "ボーカル、ヴォーカル、ボイス、歌、コーラス、ハモリ、上ハモ、下ハモ、vocal、vox、vo、voice、chorus、choir、bgv"),
        (
            0,
            "ドラム、キック、バスドラ、スネア、ハット、シンバル、ライド、クラッシュ、フロアタム、ハイタム、ロータム、クラップ、パーカッション、太鼓、\
             drum、kick、snare、hihat、hat、cymbal、ride、crash、tom、clap、perc、percussion、bd、sd、hh",
        ),
        (8, "ベース、bass"),
        (1, "ギター、アコギ、エレキ、エレアコ、ウクレレ、guitar、gt、gtr、ukulele"),
        (5, "ピアノ、鍵盤、キーボード、オルガン、エレピ、ハープシコード、チェンバロ、piano、pf、key、keyboard、organ、rhodes、ep"),
        (2, "ストリングス、弦、バイオリン、ヴァイオリン、ビオラ、チェロ、ハープ、string、violin、viola、cello、harp"),
        (
            3,
            "ブラス、金管、木管、トランペット、トロンボーン、ホルン、サックス、フルート、クラリネット、\
             brass、woodwind、trumpet、trombone、horn、sax、flute、clarinet",
        ),
        (10, "シンセ、リード、パッド、アルペジオ、synth、lead、pad、arp、pluck"),
        (7, "効果音、環境音、ノイズ、fx、sfx、se、noise、riser、impact"),
    ]
    .map(|(color, words)| ColorRule { words: words.to_string(), color: PALETTE[color] })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(words: &[&str]) -> TrackColorRules {
        let rule = |(i, w): (usize, &&str)| ColorRule { words: (*w).to_string(), color: PALETTE[i] };
        TrackColorRules::new(true, Some(words.iter().enumerate().map(rule).collect()))
    }

    #[test]
    fn 英字は単語ごとに日本語はどこでも当たる() {
        let hits = |word: &str, name: &str| rules(&[word]).color_for(name).is_some();
        for (word, name) in [
            ("hat", "Closed Hats"),
            ("vox", "LeadVox2"),
            ("guitar", "EGuitar_L"),
            ("GT", "gt1"),
            ("bass", "ＢＡＳＳ"),
            ("ギター", "えれきぎたー"),
            ("リズム、 ギター", "アコギターL"),
            ("hi hat", "Hi Hat"),
        ] {
            assert!(hits(word, name), "{word} は {name} に当たる");
        }
        for (word, name) in [("hat", "That"), ("se", "Session"), ("tom", "Custom"), ("", "Bass"), ("、,", "Bass"), ("bass", "")] {
            assert!(!hits(word, name), "{word} は {name} に当たらない");
        }
    }

    #[test]
    fn 上の行が優先で切れば付かない() {
        let mut r = rules(&["歌詞", "歌"]);
        assert_eq!(r.color_for("歌詞"), Some(PALETTE[0]));
        r.move_before(r.rows()[1].id, 0);
        assert_eq!(r.color_for("歌詞"), Some(PALETTE[1]));
        r.move_before(r.rows()[0].id, 2);
        assert_eq!(r.color_for("歌詞"), Some(PALETTE[0]));
        r.enabled = false;
        assert_eq!(r.color_for("歌詞"), None);
    }

    #[test]
    fn はじめの表で紛らわしい名前が正しい楽器になる() {
        let r = TrackColorRules::new(true, None);
        let color = |name: &str| r.color_for(name);
        for (same, names) in [
            ("drum", ["バスドラ", "Bass Drum", "HiHat"]),
            ("vocal", ["Lead Vocal", "歌", "メインボーカル"]),
            ("guitar", ["Lead Guitar", "Gt L", "アコギ"]),
            ("video", ["歌詞", "Lyrics", "背景動画"]),
            ("inst", ["オフボーカル", "song_off vocal", "カラオケ"]),
            ("bass", ["ベース", "エレキベース", "Bass 2"]),
            ("synth", ["カスタムシンセ", "Synth Pad", "SynthLead"]),
        ] {
            for name in names {
                assert_eq!(color(name), color(same), "{name}");
            }
        }
        assert_eq!(color("Track 1"), None);
        assert_eq!(r.to_saved(), None, "変えていない表は保存しない");
    }

    /// 全部消した表は、起動し直しても空のまま。
    #[test]
    fn 空の表ははじめの表に戻らない() {
        let mut r = TrackColorRules::new(true, None);
        for id in r.rows().iter().map(|r| r.id).collect::<Vec<_>>() {
            r.remove(id);
        }
        assert!(TrackColorRules::new(true, r.to_saved()).rows().is_empty());
        r.reset();
        assert_eq!(r.to_saved(), None);
    }
}
