//! v59: ノートごとのかな (`note.lyric`) を、歌詞の本文へ移す (deserialize 前)。

use serde_json::Value;

use crate::lyric_from_notes::{KanaNote, read_as_written, sort_as_sung, sung_mora, text_from_notes};
use crate::lyric_text::{Sung, align, sing_kana_brackets};
use crate::model::{MidiContent, Note};

/// 歌詞の本文を原本にした版。この版未満のファイルの本文は、かなを持つノートが無くても移す。
pub(super) const LYRIC_TEXT_VERSION: u64 = 59;

/// 曲の全部の中身を移す ([`migrate_content_lyrics`])。返り値は歌い方の変わったノートの数。
pub(super) fn migrate_note_lyrics(song: &mut Value, old_text: bool) -> usize {
    let contents = song.get_mut("clip_contents").and_then(Value::as_object_mut);
    contents.into_iter().flat_map(|c| c.values_mut()).map(|c| migrate_content_lyrics(c, old_text)).sum()
}

/// 1 つの中身の、ノートのかなを本文へ移す (旧形だけを見るので冪等)。本文があればそれが原本で、本文の足りないノートのかなだけを
/// 後ろへ足す。返り値は、移して歌い方の変わったノートの数 (1 ノートに 2 音以上、かなで書けない字、本文と違うかな、読みの
/// 分からない漢字から先に書いてあったかな)。
///
/// かなを持つノートが 1 つも無ければ、今の形と見分けが付かない。v58 までのものと分かっているとき (`old_text`) だけ移す。
pub fn migrate_content_lyrics(content: &mut Value, old_text: bool) -> usize {
    let Some(notes) = content.get_mut("notes").and_then(Value::as_array_mut) else { return 0 };
    let mut kana: Vec<KanaNote> = Vec::with_capacity(notes.len());
    for note in notes.iter_mut() {
        let lyric = note.as_object_mut().and_then(|n| n.remove("lyric"));
        let number = |key| note.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        kana.push(KanaNote {
            start_beat: number("start_beat"),
            duration_beats: number("duration_beats"),
            pitch: number("pitch") as u8,
            lyric: lyric.and_then(|l| l.as_str().map(str::to_string)),
        });
    }
    let text = content.get("lyric_text").and_then(Value::as_str).unwrap_or_default();
    let no_kana = kana.iter().all(|n| n.lyric.as_deref().unwrap_or_default().trim().is_empty());
    if no_kana && (!old_text || text.is_empty()) {
        return 0;
    }
    sort_as_sung(&mut kana);
    let mut midi = MidiContent {
        // 並べた順の番号を id にする (この頃の id は、まだ振られていないことがある)。
        notes: kana.iter().zip(1..).map(|(n, id)| Note { id, start_beat: n.start_beat, pitch: n.pitch, ..Note::default() }).collect(),
        // かなの直後の括弧は、この頃はルビでなく、中も歌った。
        lyric_text: sing_kana_brackets(text),
        lyric_readings: content.get("lyric_readings").and_then(|r| serde_json::from_value(r.clone()).ok()).unwrap_or_default(),
        ..MidiContent::default()
    };
    let al = align(&midi.lyric_text, &midi.lyric_readings, &midi.notes);
    if al.unresolved.is_none() {
        let rest = &kana[al.pairs.len()..];
        let mut text = text_from_notes(rest, sung_mora);
        if !read_as_written(&text, &mut midi.lyric_readings) {
            // カタカナは字のまま歌う。
            text = text_from_notes(rest, |kana| match sung_mora(kana).as_str() {
                "は" => "ハ".into(),
                "へ" => "ヘ".into(),
                "う" => "ウ".into(),
                mora => mora.into(),
            });
        }
        let rest = text;
        if !midi.lyric_text.is_empty() && !rest.is_empty() {
            midi.lyric_text.push('\n');
        }
        midi.lyric_text.push_str(&rest);
    }
    let al = align(&midi.lyric_text, &midi.lyric_readings, &midi.notes);
    let sung = al.sung();
    let same = |(n, id): (&KanaNote, u32)| {
        let was = n.lyric.as_deref().unwrap_or_default().trim();
        match sung.get(&id) {
            Some(Sung::Kana(now)) => crate::voicevox::sings_same(was, now),
            Some(Sung::NoLyric | Sung::Waiting) => was.is_empty(),
            None => false,
        }
    };
    let changed = kana.iter().zip(1..).filter(|&n| !same(n)).count();
    if let Some(content) = content.as_object_mut() {
        content.insert("lyric_text".into(), midi.lyric_text.into());
        content.insert("lyric_readings".into(), serde_json::json!(midi.lyric_readings));
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 中身を移した後の `(本文, ノートの歌う字 (時刻順、`_` = 歌詞なし、`…` = 読み待ち), 変わった数)`。
    fn migrated(mut content: Value) -> (String, String, usize) {
        let changed = migrate_content_lyrics(&mut content, true);
        let again = content.clone();
        assert_eq!((migrate_content_lyrics(&mut content, false), &content), (0, &again), "2 回目は何もしない");
        assert!(!content.to_string().contains("\"lyric\""));
        let midi: MidiContent = serde_json::from_value(content).unwrap();
        assert!(changed > 0 || midi.lyric_text.contains('雪') || crate::lyric_text::missing_readings(&midi.lyric_text, &midi.lyric_readings).is_empty(), "VOICEVOX に聞かない");
        let al = align(&midi.lyric_text, &midi.lyric_readings, &midi.notes);
        let sung = al.sung();
        let mut notes: Vec<&Note> = midi.notes.iter().collect();
        notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat).then(b.pitch.cmp(&a.pitch)));
        let kana = notes.iter().map(|n| match sung[&n.id] {
            Sung::Kana(k) => k,
            Sung::NoLyric => "_",
            Sung::Waiting => "…",
        });
        (midi.lyric_text.clone(), kana.collect::<Vec<_>>().join("・"), changed)
    }

    /// 1 拍ずつ並ぶノートの中身。
    fn content(kana: &[Option<&str>], text: &str, readings: Value) -> Value {
        let note = |(i, lyric): (usize, &Option<&str>)| {
            let mut note = serde_json::json!({"id": i + 1, "start_beat": i, "duration_beats": 1.0, "pitch": 60, "velocity": 100});
            if let Some(lyric) = lyric {
                note["lyric"] = (*lyric).into();
            }
            note
        };
        let notes: Vec<Value> = kana.iter().enumerate().map(note).collect();
        serde_json::json!({"type": "Midi", "notes": notes, "lyric_text": text, "lyric_readings": readings})
    }

    #[test]
    fn かなだけの歌は同じに歌う本文になる() {
        let kana = |s: &'static str| s.split('・').map(|k| (k != "_").then_some(k)).collect::<Vec<_>>();
        let plain = |s| migrated(content(&kana(s), "", serde_json::json!({})));
        let same = |text: &str, sung: &str| (text.to_string(), sung.to_string(), 0);
        assert_eq!(plain("き・み・は・そ・う・コ・ー・ヒ・ー"), same("きみはそうコーヒー", "き・み・は・そ・う・コ・ー・ヒ・ー"));
        assert_eq!(plain("あ・っ・きゃ・を"), same("あ っきゃを", "あ・っ・きゃ・を"));
        assert_eq!(plain("_・あ・らー・_・_"), same("らあら", "ら・あ・ら・_・_"));
        assert_eq!(plain("_・_"), same("", "_・_"));
        // 1 ノートに 1 音で書けないもの。
        assert_eq!(plain("しゃら・雪・あ"), ("しゃらあ".into(), "しゃ・ら・あ".into(), 2));
    }

    /// 同時に鳴るノートと、並びのばらばらなノートも、歌っていたかなのまま。
    #[test]
    fn 並びがばらばらでも取り違えない() {
        let note = |start: f64, pitch: u8, lyric: &str| serde_json::json!({"start_beat": start, "duration_beats": 0.5, "pitch": pitch, "velocity": 100, "lyric": lyric});
        let notes = [note(4.0, 60, "え"), note(0.0, 60, "い"), note(0.0, 64, "あ"), note(1.0, 60, "う")];
        let (text, sung, changed) = {
            let mut c = serde_json::json!({"type": "Midi", "notes": notes});
            for (id, n) in c["notes"].as_array_mut().unwrap().iter_mut().enumerate() {
                n["id"] = (id + 1).into();
            }
            migrated(c)
        };
        assert_eq!((text.as_str(), sung.as_str(), changed), ("あい う\nえ", "あ・い・う・え", 0));
    }

    #[test]
    fn 本文のある歌は本文のまま() {
        let r = || serde_json::json!({"雪": "ゆき", "雪は": "ゆきわ"});
        let some = |s: &'static str| s.split('・').map(Some).collect::<Vec<_>>();
        assert_eq!(migrated(content(&some("ゆ・き・わ"), "雪は", r())), ("雪は".into(), "ゆ・き・わ".into(), 0));
        assert_eq!(migrated(content(&some("ゆ・き・わ・は・な"), "雪は", r())), ("雪は\nはな".into(), "ゆ・き・わ・は・な".into(), 0), "足りない分を足す");
        assert_eq!(migrated(content(&some("す・き・わ"), "雪は", r())), ("雪は".into(), "ゆ・き・わ".into(), 1), "本文が原本");
        assert_eq!(migrated(content(&some("あ・ゆ・き"), "あ雪", serde_json::json!({}))), ("あ雪".into(), "あ・…・…".into(), 2), "読みが無い");
        let none = || serde_json::json!({});
        assert_eq!(migrated(content(&[Some("あ"), None, None], "あ雪", none())), ("あ雪".into(), "あ・…・…".into(), 0), "かなの無いノートは数えない");
        assert_eq!(migrated(content(&some("は・れ・こ・ー"), "ハレコー", none())), ("ハレコー".into(), "ハ・レ・コ・ー".into(), 0), "カタカナも同じ音");
        let echo = "ね・え・ね・え・き・み";
        assert_eq!(migrated(content(&some(echo), "ねえ(ねえ) きみ", none())), ("ねえ (ねえ) きみ".into(), echo.into(), 0), "括弧の中も歌った");
        let kimi = || serde_json::json!({"きみは": "きみわ"});
        assert_eq!(migrated(content(&some("き・み・わ・き・み・は"), "きみは", kimi())), ("きみは\nきみハ".into(), "き・み・わ・き・み・ハ".into(), 0), "同じ文節を違う音で歌う");
        // かなを持つノートが無い (ノートを描く前、読みが届く前、かなを全部消した)。
        assert_eq!(migrated(content(&[], "ねえ(ねえ)", none())), ("ねえ (ねえ)".into(), String::new(), 0));
        assert_eq!(migrated(content(&[None, None], "雪 ねえ(ねえ)", none())), ("雪 ねえ (ねえ)".into(), "…・…".into(), 0));
        assert_eq!(migrated(content(&[None, None, None], "さくら", none())), ("さくら".into(), "さ・く・ら".into(), 2), "「ら」と歌っていた");
    }
}
