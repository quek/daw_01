//! 歌詞の字幕 (カラオケ、`docs/plan_daw_screen_mv.md` P7): 歌声クリップの本文から、いま出す 1 行
//! (= 1 フレーズ) と、そのうち歌い終えた文字数 (wipe の位置) を出す。本文とノートの対応は
//! [`crate::lyric_text::align`] (歌・歌詞タブ・ピアノロールの歌詞の帯と同じ 1 本)。

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::lyric_text::{align, is_prolonged};
use crate::model::{Clip, MidiContent, Note, at_or_after};

/// 行を歌い出しの何拍前から出すか。
pub const LEAD_BEATS: f64 = 1.0;
/// 行を歌い終えてから何拍残すか (次の行が出ればそちらに替わる)。
pub const HOLD_BEATS: f64 = 1.0;

/// いま出す行。
#[derive(Debug, Clone, PartialEq)]
pub struct KaraokeLine {
    /// 表示する文字 (ルビと `ー` は出さない)。
    pub text: String,
    /// 先頭から何文字目まで歌ったか (小数はその文字の途中)。
    pub sung_chars: f32,
    /// このクリップの分は歌い終えて、残しているだけ (次のクリップの行があれば、そちらを出す)。
    pub done: bool,
}

/// 表示の 1 かたまり: 文字数と、歌う区間 (ノートの無いかたまりは `None` = 前が終われば済み)。
struct Piece {
    chars: usize,
    span: Option<(f64, f64)>,
}

/// クリップ `clip` (中身 `content`) の content-local 拍 `beat` で出す行。本文が無い / 歌う行の外なら `None`。
///
/// 歌う区間は、窓の中で鳴っている分 ([`Clip::windowed_note_len`])。同じ本文を割ったクリップでは、窓より前の字は歌い終えたもの、
/// 後の字はまだ歌わないもの (次のクリップが歌う) として塗る。
///
/// 塗りだけは拍 `sung_to` まで進める (ふだんは `beat` と同じ。止めて映す絵では、行を替えずに塗りきる)。
#[must_use]
pub fn karaoke_at(clip: &Clip, content: &MidiContent, beat: f64, sung_to: f64) -> Option<KaraokeLine> {
    let text = &content.lyric_text;
    if text.is_empty() {
        return None;
    }
    let al = align(text, &content.lyric_readings, &content.notes);
    let notes: HashMap<u32, &Note> = content.notes.iter().map(|n| (n.id, n)).collect();
    // (行, かたまり) ごとの歌う区間 = 受けたノートの最初の頭から最後の終わりまで。
    let mut spans: BTreeMap<(usize, usize), (f64, f64)> = BTreeMap::new();
    // 窓の終わりより後ろにあって、このクリップでは歌わないかたまり。
    let mut later: HashSet<(usize, usize)> = HashSet::new();
    for (k, ids) in al.unit_notes() {
        let notes = || ids.iter().filter_map(|id| notes.get(id));
        let sung = notes().filter_map(|n| Some((n.start_beat, n.start_beat + clip.windowed_note_len(n)?)));
        if let Some(span) = sung.reduce(|(a, b), (c, d)| (a.min(c), b.max(d))) {
            spans.insert(k, span);
        } else if notes().any(|n| at_or_after(n.start_beat, clip.content_window().1)) {
            later.insert(k);
        }
    }
    // 行の区間 (BTreeMap は行順なので、行ごとに畳む)。
    let mut line_spans: Vec<(usize, (f64, f64))> = Vec::new();
    for (&(li, _), &(s, e)) in &spans {
        match line_spans.last_mut() {
            Some((l, (ls, le))) if *l == li => (*ls, *le) = (ls.min(s), le.max(e)),
            _ => line_spans.push((li, (s, e))),
        }
    }
    // 歌い出しが `beat + LEAD_BEATS` までに来ている最後の行。ただし前の行をまだ歌っている間は前の行
    // (続けて歌うフレーズで、前の行の終わりの塗りを飛ばさない)。
    let k = line_spans.iter().rposition(|(_, (s, _))| *s - LEAD_BEATS <= beat)?;
    let k = if k > 0 && beat < line_spans[k - 1].1.1 { k - 1 } else { k };
    let (li, (_, end)) = line_spans[k];
    if beat > end + HOLD_BEATS {
        return None;
    }
    let line = al.lines.get(li)?;
    let mut out = String::new();
    let mut pieces: Vec<Piece> = Vec::new();
    for (ui, u) in line.units.iter().enumerate() {
        let span = spans.get(&(li, ui)).copied();
        let base: String = text[u.base.clone()].chars().filter(|&c| !is_prolonged(c)).collect();
        if base.is_empty() {
            // `ー` は出さず、直前の文字の wipe を伸ばす。
            match pieces.last_mut() {
                Some(p) => p.span = span.map(|(s, e)| p.span.map_or((s, e), |(ps, pe)| (ps.min(s), pe.max(e)))).or(p.span),
                None => pieces.push(Piece { chars: 0, span }),
            }
            continue;
        }
        out.push_str(&base);
        let span = span.or_else(|| later.contains(&(li, ui)).then_some((f64::INFINITY, f64::INFINITY)));
        pieces.push(Piece { chars: base.chars().count(), span });
    }
    Some(KaraokeLine { text: out, sung_chars: sung_chars(&pieces, sung_to), done: at_or_after(beat, end) })
}

/// 歌い終えた文字数: 済んだかたまりの文字数 + 歌っている途中のかたまりの割合。
fn sung_chars(pieces: &[Piece], beat: f64) -> f32 {
    let mut sung = 0.0_f64;
    for p in pieces {
        match p.span {
            Some((s, _)) if beat <= s => break,
            Some((s, e)) if beat < e => {
                sung += p.chars as f64 * (beat - s) / (e - s).max(1e-9);
                break;
            }
            _ => sung += p.chars as f64,
        }
    }
    sung as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 中身の `start`〜`end` 拍を見せるクリップで、`beat` に出す行。
    fn windowed(content: &MidiContent, (start, end): (f64, f64), beat: f64) -> Option<KaraokeLine> {
        let clip = Clip { start_beat: 100.0, length_beats: end - start, content_offset_beats: start, ..Clip::default() };
        super::karaoke_at(&clip, content, beat, beat)
    }

    fn karaoke_at(content: &MidiContent, beat: f64) -> Option<KaraokeLine> {
        windowed(content, (-50.0, 50.0), beat)
    }

    /// 1 拍ずつのノート `n` 個 (`gap` 拍目から先は 4 拍空ける)。
    fn content(text: &str, n: usize, gap: usize) -> MidiContent {
        let notes = (0..n)
            .map(|i| {
                let start = i as f64 + if i >= gap { 4.0 } else { 0.0 };
                Note { id: i as u32 + 1, start_beat: start, duration_beats: 1.0, pitch: 60, ..Note::default() }
            })
            .collect();
        MidiContent { notes, lyric_text: text.to_string(), ..Default::default() }
    }

    #[test]
    fn 行は歌い出しの少し前に替わり_歌い終えて少しで消える() {
        // 1 行目 = 拍 0..3、2 行目 = 拍 7..9。
        let c = content("あいう\nえお", 5, 3);
        assert_eq!(karaoke_at(&c, -0.5).map(|k| k.text), Some("あいう".into()));
        assert_eq!(karaoke_at(&c, -1.5), None, "歌い出しの LEAD より前は出さない");
        assert_eq!(karaoke_at(&c, 3.5).map(|k| k.text), Some("あいう".into()), "歌い終えて HOLD の間は残す");
        assert_eq!(karaoke_at(&c, 4.5), None, "次の行の LEAD まで空く");
        assert_eq!(karaoke_at(&c, 6.2).map(|k| k.text), Some("えお".into()));
        // 続けて歌う行: 1 行目 = 拍 0..3、2 行目 = 拍 3..5。1 行目を歌い終えるまで替えない。
        let c = content("あいう\nえお", 5, 99);
        assert_eq!(karaoke_at(&c, 2.5).map(|k| k.text), Some("あいう".into()));
        assert_eq!(karaoke_at(&c, 3.0).map(|k| k.text), Some("えお".into()));
    }

    #[test]
    fn wipe_はノートの時刻で進み_漢字は読みのノート全体_ーは前の文字を伸ばす() {
        let c = content("雪(ゆき)ーあ", 4, 99);
        // 雪 = 拍 0..2 (ゆ・き)、ー = 拍 2..3 で雪を伸ばす、あ = 拍 3..4。
        let k = karaoke_at(&c, 1.5).unwrap();
        assert_eq!(k.text, "雪あ", "ルビと ー は出さない");
        assert!((k.sung_chars - 0.5).abs() < 1e-6, "{}", k.sung_chars);
        assert!((karaoke_at(&c, 3.0).unwrap().sung_chars - 1.0).abs() < 1e-6);
        assert!((karaoke_at(&c, 3.5).unwrap().sung_chars - 1.5).abs() < 1e-6);
        assert!((karaoke_at(&c, 4.5).unwrap().sung_chars - 2.0).abs() < 1e-6);
        // ルビを付けた `ー` も。
        for text in ["ねー(え)あ", "ねー(ねえ)あ"] {
            let k = karaoke_at(&content(text, 3, 99), 1.0).unwrap();
            assert_eq!((k.text.as_str(), k.sung_chars), ("ねあ", 0.5), "{text}");
        }
        // 左端を外へ伸ばしたクリップの、中身の頭より前のノートでも同じ。
        let mut early = c.clone();
        early.notes.iter_mut().for_each(|n| n.start_beat -= 3.0);
        for beat in [-0.5, 1.5, 3.0, 3.5, 4.5] {
            assert_eq!(karaoke_at(&early, beat - 3.0), karaoke_at(&c, beat), "{beat}");
        }
    }

    /// 1 行を 2.5 拍で割ったクリップ: 前のクリップは境目で「う」を歌い終え、「え」はまだ塗らない。後ろのクリップは、前で歌った字を
    /// 塗り終えた姿から始まる。
    #[test]
    fn 割ったクリップは自分が鳴らす分だけを塗る() {
        let c = content("あいうえ", 4, 99);
        let at = |window, beat| windowed(&c, window, beat).map(|k| (k.text, k.sung_chars));
        assert_eq!(at((0.0, 2.5), 2.25), Some(("あいうえ".into(), 2.5)), "「う」は半拍で歌い終える");
        assert_eq!(at((0.0, 2.5), 3.2), Some(("あいうえ".into(), 3.0)));
        assert_eq!(at((0.0, 2.5), 3.6), None);
        assert_eq!(at((2.5, 8.0), 2.6), Some(("あいうえ".into(), 3.0)));
        assert_eq!(at((2.5, 8.0), 3.5), Some(("あいうえ".into(), 3.5)));
    }
}
