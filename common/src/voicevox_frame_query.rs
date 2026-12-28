//! エンジンが返す歌のクエリ (`FrameAudioQuery`) — 形の確かめと、そこからの 1 フレーズの切り出し。
//!
//! 合成 (daw_plugin_host) は塊の答えから 1 フレーズを切り出して `/frame_synthesis` へ渡し、口パク (daw_gui) は音素の
//! 長さを読む。どちらも [`FrameQuery::parse`] を通るので、数の合わない答えはキャッシュにも入らない。

use std::ops::Range;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::voicevox::{OUTPUT_SAMPLE_RATE, Phoneme, REST_PHONEME};

/// `/sing_frame_audio_query` の答え。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameQuery {
    phonemes: Vec<FramePhoneme>,
    f0: Vec<f64>,
    volume: Vec<f64>,
    /// 0.27 から (0.25 の答えには無い)。
    #[serde(skip_serializing_if = "Option::is_none")]
    tension: Option<Vec<f64>>,
    /// ほかの項目 (`volumeScale` など) は、そのまま引き継ぐ。
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct FramePhoneme {
    phoneme: String,
    frame_length: u32,
    /// 0.27 から。
    #[serde(skip_serializing_if = "Option::is_none")]
    seeding: Option<Seeding>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// 音素の乱数。`seed` から作った乱数列を、`offset` frame 進めたところから使う。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Seeding {
    seed: i32,
    offset: i32,
}

/// 塊の答えから 1 フレーズを切り出す範囲 (どれも塊の frame。[`crate::voicevox_phrase::ChunkQuery::cut`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhraseCut {
    /// 切り出す窓 (フレーズの note + 前後の余白)。
    pub window: Range<usize>,
    /// 手前のフレーズの note の終わり (無ければ 0)。ここまでは手前のフレーズの声。
    pub prev_end: usize,
    /// このフレーズの note の終わり。
    pub end: usize,
}

impl FrameQuery {
    /// 答えの本文を読む。どの frame 列も音素の長さの合計と同じ長さでなければ `Err`。
    pub fn parse(body: &[u8]) -> Result<Self> {
        let query: Self = serde_json::from_slice(body).context("parsing FrameAudioQuery")?;
        let frames: usize = query.phonemes.iter().map(|p| p.frame_length as usize).sum();
        let lens = [query.f0.len(), query.volume.len(), query.tension.as_ref().map_or(frames, Vec::len)];
        anyhow::ensure!(
            frames > 0 && lens.iter().all(|n| *n == frames),
            "FrameAudioQuery の frame の数が合わない (音素 {frames} / 列 {lens:?})"
        );
        Ok(query)
    }

    /// frame の総数。
    #[must_use]
    pub fn frames(&self) -> usize {
        self.f0.len()
    }

    /// 音素の並び (口パクが読む)。
    #[must_use]
    pub fn phonemes(&self) -> Vec<Phoneme> {
        let phoneme = |p: &FramePhoneme| Phoneme { phoneme: p.phoneme.clone(), frame_length: p.frame_length };
        self.phonemes.iter().map(phoneme).collect()
    }

    /// `/frame_synthesis` に渡す本文。[`OUTPUT_SAMPLE_RATE`] で描かせる (エンジンが入れてくる既定は 24 kHz)。
    #[must_use]
    pub fn into_synthesis_body(mut self) -> String {
        self.rest.insert("outputSamplingRate".into(), OUTPUT_SAMPLE_RATE.into());
        serde_json::json!(self).to_string()
    }

    /// 1 フレーズを切り出す。余白に掛かる**隣のフレーズの声は無音にする**。
    ///
    /// 切り出したものの合成結果は、隣を編集しても使い回す ([`crate::voicevox_cache::key_for_sing_phrase`] は隣の中身を
    /// 見ない)。隣の声が入ったままだと、隣の note を消した / ミュートした / 遠ざけた後も、その出だしや終わりが余白で
    /// 鳴り続ける。
    ///
    /// - 自分の声 = 手前のフレーズの終わりから、note の後ろで最初に鳴る音素の頭まで。次の note の頭で見ないのは、子音が
    ///   note の頭より手前に出るため (休符の中の子音は次のフレーズの声)。
    /// - 音素は窓の境界で切り詰め、自分の声の外を休符に替える。頭を切り詰めた音素は、切ったぶん乱数列を進める。
    /// - 音量とテンションも外を 0 にする。**`f0` は外もそのまま残す** — 0 にすると、つながりが急に変わるぶん自分の声の端の
    ///   音量まで動く (小夜/SAYO のソングで最大 1.6 dB。残せば 1.0 dB で、同じ楽譜を合成し直したときのばらつきと
    ///   同じくらい)。
    #[must_use]
    pub fn cut(&self, cut: &PhraseCut) -> Self {
        let frames = self.frames();
        let window = cut.window.start.min(frames)..cut.window.end.min(frames);
        let mut own = cut.prev_end..frames;
        let mut phonemes = Vec::with_capacity(self.phonemes.len());
        let mut cursor = 0;
        for p in &self.phonemes {
            let span = cursor..cursor + p.frame_length as usize;
            cursor = span.end;
            if own.end == frames && span.start >= cut.end && p.phoneme != REST_PHONEME {
                own.end = span.start;
            }
            let (start, end) = (span.start.max(window.start), span.end.min(window.end));
            if end <= start {
                continue;
            }
            let mut p = p.clone();
            p.frame_length = (end - start) as u32;
            if !own.contains(&span.start) {
                p.phoneme = REST_PHONEME.to_owned();
            }
            if let Some(seeding) = &mut p.seeding {
                seeding.offset = seeding.offset.saturating_add((start - span.start) as i32);
            }
            phonemes.push(p);
        }
        let own_voice = |values: &Vec<f64>| -> Vec<f64> {
            window.clone().map(|i| if own.contains(&i) { values[i] } else { 0.0 }).collect()
        };
        Self {
            phonemes,
            f0: self.f0[window.clone()].to_vec(),
            volume: own_voice(&self.volume),
            tension: self.tension.as_ref().map(own_voice),
            rest: self.rest.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 10 frame の答え (音素は 3 / 4 / 3)。`edit` で 1 か所だけ変える。
    fn reply(edit: impl FnOnce(&mut Value)) -> Result<FrameQuery> {
        let ramp: Vec<f64> = (0..10).map(f64::from).collect();
        let mut body = json!({
            "f0": ramp, "volume": ramp,
            "phonemes": [
                {"phoneme": "pau", "frame_length": 3, "note_id": null},
                {"phoneme": "r", "frame_length": 4, "note_id": "note0"},
                {"phoneme": "a", "frame_length": 3, "note_id": "note0"},
            ],
            "volumeScale": 1.0, "outputSamplingRate": 24000, "outputStereo": false,
        });
        edit(&mut body);
        FrameQuery::parse(body.to_string().as_bytes())
    }

    #[test]
    fn parse_refuses_a_reply_whose_counts_disagree() {
        assert_eq!(reply(|_| {}).unwrap().frames(), 10);
        let too_short = json!([0.0, 1.0]);
        for key in ["f0", "volume", "tension"] {
            assert!(reply(|b| b[key] = too_short.clone()).is_err(), "{key} が短い");
        }
        assert!(reply(|b| b["phonemes"][1]["frame_length"] = json!(5)).is_err(), "音素が長い");
        // 長さの無い音素を 0 と読むと、全部の音素が消えて無音になる。
        assert!(reply(|b| b["phonemes"][1] = json!({"phoneme": "r", "frameLength": 4})).is_err());
        assert!(reply(|b| *b = json!({"f0": [], "volume": [], "phonemes": []})).is_err(), "空");
        // 0.27 は値の無いテンションを null で返すことがある。
        assert!(reply(|b| b["tension"] = Value::Null).is_ok());
    }

    /// 隣の無い切り出し (窓の中は全部自分の声)。
    fn alone(window: Range<usize>) -> PhraseCut {
        PhraseCut { end: window.end, window, prev_end: 0 }
    }

    fn body(query: FrameQuery) -> Value {
        serde_json::from_str(&query.into_synthesis_body()).unwrap()
    }

    #[test]
    fn cut_trims_the_frames_and_the_phonemes() {
        let query = reply(|_| {}).unwrap();
        let out = body(query.cut(&alone(2..8)));
        assert_eq!(out["f0"], json!([2.0, 3.0, 4.0, 5.0, 6.0, 7.0]));
        assert_eq!(out["volume"], out["f0"]);
        // 境界で切り詰められる: pau 3→1、r 4→4、a 3→1。
        let lengths = |q: &FrameQuery| q.phonemes().iter().map(|p| p.frame_length).collect::<Vec<_>>();
        assert_eq!(lengths(&query.cut(&alone(2..8))), [1, 4, 1]);
        // 範囲の外の音素は落ちる。塊より広い窓は、塊までで止まる。
        assert_eq!(lengths(&query.cut(&alone(0..3))), [3]);
        assert_eq!(query.cut(&alone(5..99)).frames(), 5);
        // ほかの項目は引き継ぎ、描く rate だけ 48 kHz に替える。0.25 の答えに無い項目は作らない。
        assert_eq!((&out["volumeScale"], &out["phonemes"][1]["note_id"]), (&json!(1.0), &json!("note0")));
        assert_eq!(out["outputSamplingRate"], json!(48_000));
        assert!(out.get("tension").is_none() && out["phonemes"][0].get("seeding").is_none());
    }

    /// 余白に掛かる隣のフレーズの声は無音になる (隣を消しても、その切れ端が鳴り続けない)。
    /// 並びは「休符 2 | ら | 休符 | か (子音は note の頭より手前) | 休符 | さ (同)」。
    #[test]
    fn cut_silences_the_neighbours() {
        let ph = |name: &str, len: usize| json!({"phoneme": name, "frame_length": len, "seeding": {"seed": 7, "offset": 0}});
        // frame:      0    2    3    8     10   11   16    18   19   24    26
        let phonemes = [("pau", 2), ("r", 1), ("a", 5), ("pau", 2), ("k", 1), ("a", 5), ("pau", 2), ("s", 1), ("a", 5), ("pau", 2)];
        let ramp: Vec<f64> = (0..26).map(|i| f64::from(i) + 1.0).collect();
        let query = json!({
            "f0": ramp, "volume": ramp, "tension": ramp,
            "phonemes": phonemes.map(|(n, l)| ph(n, l)),
        });
        let query = FrameQuery::parse(query.to_string().as_bytes()).unwrap();
        // 真ん中の「か」 (note は 11..16) を、両隣に 4 frame 掛かる余白を付けて切り出す。
        let out = query.cut(&PhraseCut { window: 4..22, prev_end: 8, end: 16 });
        let got: Vec<(&str, u32)> = out.phonemes.iter().map(|p| (p.phoneme.as_str(), p.frame_length)).collect();
        assert_eq!(got, [("pau", 4), ("pau", 2), ("k", 1), ("a", 5), ("pau", 2), ("pau", 1), ("pau", 3)]);
        // 音量とテンションは自分の声 (8..18) だけ残し、音高は全部残す。
        let own: Vec<f64> = (4..22).map(|i| if (8..18).contains(&i) { ramp[i] } else { 0.0 }).collect();
        assert_eq!((&out.volume, out.tension.as_ref()), (&own, Some(&own)));
        assert_eq!(out.f0, ramp[4..22]);
        // 頭を 1 frame 切った「ら」の母音 (3..8) だけ、乱数列も 1 frame 進む。
        let offsets: Vec<i32> = out.phonemes.iter().map(|p| p.seeding.as_ref().unwrap().offset).collect();
        assert_eq!(offsets, [1, 0, 0, 0, 0, 0, 0]);
        // 切り出したものも、同じ関門を通る。
        assert!(FrameQuery::parse(out.into_synthesis_body().as_bytes()).is_ok());
    }
}
