//! ノートごとのかなから、歌詞の本文を作る。v58 までの曲 (ノートがかなを持つ) を開くときの変換
//! ([`crate::project::migrate_legacy_song`]) と、MIDI ファイルの歌詞の取り込みが使う。
//!
//! 作る本文の対応は [`crate::lyric_text::align`] と同じ (時刻順に 1 音 = 1 ノート)。区切りはノートの休みから入れる: 1 拍以上で
//! 行を替え、半拍以上で空白。

use std::collections::BTreeMap;

use crate::lyric_text::{UnitKind, is_kana, is_prolonged, parse, phrases_to_hear, sing_kana_brackets, to_hiragana, unit_morae};
use crate::voicevox::{is_small_kana, split_into_morae};

/// かなを持つノート 1 つ。
#[derive(Debug, Clone)]
pub struct KanaNote {
    pub start_beat: f64,
    pub duration_beats: f64,
    pub pitch: u8,
    pub lyric: Option<String>,
}

/// これ以上の休みで行を替える (拍)。
const LINE_REST_BEATS: f64 = 1.0;
/// これ以上の休みに空白を入れる (拍)。
const WORD_REST_BEATS: f64 = 0.5;
const EPS_BEATS: f64 = 1e-6;

/// `notes` を [`crate::lyric_text::align`] が当てる順 (時刻順、同時刻は高い順) に並べる。
pub fn sort_as_sung(notes: &mut [KanaNote]) {
    notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat).then(b.pitch.cmp(&a.pitch)));
}

/// `notes` ([`sort_as_sung`] 済み) のかなをつないだ本文。1 ノートの分は `write` (かな、無いノートは空文字列を渡す) が書く。後ろに
/// 続くかなの無いノートは書かない。
#[must_use]
pub fn text_from_notes(notes: &[KanaNote], write: impl Fn(&str) -> String) -> String {
    let kana = |n: &KanaNote| n.lyric.as_deref().map(str::trim).unwrap_or_default().to_string();
    let sung = notes.iter().rposition(|n| !kana(n).is_empty()).map_or(0, |last| last + 1);
    let mut text = String::new();
    let mut end = f64::INFINITY;
    for n in &notes[..sung] {
        let piece = write(&kana(n));
        let rest = n.start_beat - end;
        let word = |c: char| c.is_alphanumeric() && !is_kana(c) && !is_prolonged(c);
        // 小書きのかなは前の字と 1 音に、括弧は前の字のルビに、かなでない字は前の字と 1 語になるので、くっつけない。
        let joins_last = |c: char| is_small_kana(c) || matches!(c, '(' | '（');
        let sticks = !text.is_empty() && piece.starts_with(joins_last) || text.ends_with(word) && piece.starts_with(word);
        if rest >= LINE_REST_BEATS - EPS_BEATS {
            text.push('\n');
        } else if rest >= WORD_REST_BEATS - EPS_BEATS || sticks {
            text.push(' ');
        }
        text.push_str(&piece);
        end = n.start_beat + n.duration_beats;
    }
    text
}

/// 1 ノートが歌う 1 音 (v58 までの曲の変換で使う)。歌詞の無いノートと、かなで書けない字のノートは「ら」、2 音以上は頭の 1 音。
#[must_use]
pub fn sung_mora(lyric: &str) -> String {
    let kana: String = lyric.chars().filter(|&c| is_kana(c)).collect();
    if kana.is_empty() {
        let held = lyric.chars().any(crate::voicevox::is_prolongation);
        return if held { crate::voicevox::PROLONGED_SOUND_MARK.to_string() } else { "ら".to_string() };
    }
    split_into_morae(&kana).swap_remove(0)
}

/// 本文 `text` の「は」「へ」「う」を字のとおりに歌うよう、それを含む文節の読みを字のまま `readings` に入れる。入れておけば
/// VOICEVOX に聞かない。文節を書き換えれば聞くので、発音どおり (わ / え / お) になる。同じ文節に違う読みがもう入っていれば変えず、
/// `false`。
pub fn read_as_written(text: &str, readings: &mut BTreeMap<String, String>) -> bool {
    let mut all = true;
    for line in parse(text) {
        for (phrase, _) in phrases_to_hear(text, &line) {
            let written = to_hiragana(&phrase);
            all &= *readings.entry(phrase).or_insert_with(|| written.clone()) == written;
        }
    }
    all
}

/// 取り込んだ歌詞 `lyric` (歌詞の付いたノート 1 つ) を、そのノートと、続く歌詞の無いノートの `notes` 個で歌う: `(本文に書く字, 使った
/// ノートの数, 書ききれずに削ったか)`。1 音 = 1 ノートに合わせないと、後ろの歌詞が全部ずれる。読みの分からない漢字は、残りのノートを
/// 全部使うとみなす。歌える字が無ければ (伸ばす印の「-」など) `None`。
#[must_use]
pub fn fit_notes(lyric: &str, notes: usize) -> Option<(String, usize, bool)> {
    let text = sing_kana_brackets(lyric);
    let units: Vec<_> = parse(&text).into_iter().flat_map(|l| l.units).collect();
    let morae: Vec<Option<usize>> = units.iter().map(|u| unit_morae(&text, u, &BTreeMap::new()).map(|m| m.len())).collect();
    let known: usize = morae.iter().flatten().sum();
    let mut unread = morae.iter().filter(|m| m.is_none()).count();
    if known + unread == 0 {
        return None;
    }
    let mut spare = notes.saturating_sub(known + unread);
    let mut used = 0;
    for (u, morae) in units.iter().zip(morae) {
        let takes = morae.unwrap_or_else(|| {
            unread -= 1;
            1 + if unread == 0 { std::mem::take(&mut spare) } else { 0 }
        });
        // 1 つのルビは途中で切れないので、頭のかたまりはそのまま残す。
        if u.kind != UnitKind::Skip && used > 0 && used + takes > notes {
            return Some((text[..u.base.start].to_string(), used, true));
        }
        used += takes;
    }
    Some((text, used, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 休みで区切り_歌えない字は書かない() {
        let text = |notes: &[(f64, Option<&str>)]| {
            let note = |&(start_beat, lyric): &(f64, Option<&str>)| KanaNote {
                start_beat,
                duration_beats: 0.5,
                pitch: 60,
                lyric: lyric.map(str::to_string),
            };
            text_from_notes(&notes.iter().map(note).collect::<Vec<_>>(), sung_mora)
        };
        let (a, i, u) = (Some("あ"), Some("い"), Some("う"));
        assert_eq!(text(&[(4.0, a), (4.5, i), (5.5, u), (7.0, a), (7.75, i)]), "あい う\nあい");
        assert_eq!(text(&[(0.0, a), (0.5, Some("っ")), (1.0, Some("きゃ"))]), "あ っきゃ", "小書きは前の字とくっつけない");
        assert_eq!(text(&[(0.0, None), (0.5, a), (1.0, Some(" ")), (1.5, i), (2.0, None)]), "らあらい");
        assert_eq!(text(&[(0.0, Some("しゃら")), (0.5, Some("らー")), (1.0, Some("ー")), (1.5, Some("雪"))]), "しゃらーら");
        assert_eq!(text(&[(0.0, None), (0.5, None)]), "");
    }
}
