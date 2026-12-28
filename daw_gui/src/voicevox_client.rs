//! VOICEVOX HTTP client — 声の一覧 (`/singers` `/speakers`) と、口パクの音素・読みの問い合わせ。
//!
//! 音声の**合成**は daw_plugin_host の builtin (`daw_plugin_host::builtin::voicevox_synth`) が持つ。楽譜とクエリの形・
//! キャッシュの鍵は両プロセスで使うので `common::voicevox*` にある。
//!
//! すべて blocking (background thread で呼ぶ前提)。

use std::hash::{Hash, Hasher};
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::blocking::{Client, RequestBuilder};

use common::app_dirs::AppDirs;
use common::voicevox::{
    DEFAULT_TALK_SPEAKER_ID, ENGINE_WORK_TIMEOUT, FRAME_RATE, Phoneme, REST_PHONEME, VOICEVOX_URL,
    talk_pre_silence_frames, urlencoding_encode,
};
use common::voicevox_cache::{
    CacheKey, CacheKind, VoiceVoxDiskCache, key_for_sing_phrase, key_for_sing_query, key_for_talk_query,
};
use common::voicevox_engine_info::{EngineInfo, Identified, identify, parse_voices};
pub use common::voicevox_engine_info::{StyleKind, VoiceVoxSinger, VoiceVoxStyle};
use common::voicevox_frame_query::FrameQuery;
use common::voicevox_phrase::{Phrase, build_chunk_query};

/// 声の一覧と版の timeout (どれも軽い)。計算を頼むときは [`ENGINE_WORK_TIMEOUT`] に延ばす。
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// **HTTP はすべてここで作る client を通す** (timeout の無い client を作らない)。エンジンが応答を返さないと、背景
/// thread が永久に待ち、「口パク生成中」の表示が点いたままになる (2026-08-22 修正)。
fn http_client() -> Result<Client> {
    Client::builder().timeout(HTTP_TIMEOUT).build().context("building HTTP client")
}

/// 送って本文を読む。`Ok(None)` = エンジンが断った (同じことを聞けば、また断られる)、`Err` = 届かない / 返事が来ない。
fn send(what: &str, request: RequestBuilder) -> Result<Option<String>> {
    let resp = request.send().with_context(|| format!("{what} request failed"))?;
    let status = resp.status();
    let body = resp.text().with_context(|| format!("reading {what} response"))?;
    if status.is_success() {
        return Ok(Some(body));
    }
    let preview: String = body.chars().take(200).collect();
    tracing::warn!(what, %status, preview, "VOICEVOX エンジンが断った");
    Ok(None)
}

fn get(http: &Client, path: &str) -> Result<String> {
    send(path, http.get(format!("{VOICEVOX_URL}{path}")))?.with_context(|| format!("{path} を断られた"))
}

/// VOICEVOX engine の `/singers` を叩いて、歌声に使えるキャラクター + スタイル一覧を取得。blocking。
/// engine 未起動 / 起動直後 (= まだ ready でない) なら `Err`、リトライ可能。
pub fn fetch_singers() -> Result<Vec<VoiceVoxSinger>> {
    fetch_voices("/singers")
}

/// (talk) VOICEVOX engine の `/speakers` を叩いて全 talk キャラクター + スタイル一覧を取得する
/// (`docs/plan_voicevox_talk.md` §4)。各 style の `id` が `/audio_query` + `/synthesis` に渡す talk speaker id。
pub fn fetch_speakers() -> Result<Vec<VoiceVoxSinger>> {
    fetch_voices("/speakers")
}

/// 選べる声の一覧。歌い方だけのスタイルは、歌声に使うと合成が失敗するので外す。
fn fetch_voices(path: &str) -> Result<Vec<VoiceVoxSinger>> {
    let mut voices = parse_voices(&get(&http_client()?, path)?)?;
    for v in &mut voices {
        v.styles.retain(|s| s.kind != StyleKind::SingingTeacher);
    }
    voices.retain(|v| !v.styles.is_empty());
    Ok(voices)
}

/// 口パクが音素を知りたい声 1 つ。
pub enum LipsyncVoice {
    /// 歌のフレーズ 1 つ。`bpm` と `chunk_secs` は、合成に渡すものと同じ。
    Sing { phrase: Phrase, bpm: f32, chunk_secs: f32 },
    /// 読み上げる文と声と話速 (高さ・抑揚・音量は、音素の長さを変えない)。
    Talk { text: String, speaker_id: u32, speed_scale: f32 },
}

impl Hash for LipsyncVoice {
    /// 混ぜるのは**音素を変えるものだけ**。歌はフレーズのキャッシュの鍵 ([`key_for_sing_phrase`]) と同じ材料。
    fn hash<H: Hasher>(&self, h: &mut H) {
        match self {
            Self::Sing { phrase, bpm, chunk_secs } => {
                (phrase.score(*bpm).json, phrase.rests, phrase.speaker_id, chunk_secs.to_bits()).hash(h);
            }
            Self::Talk { text, speaker_id, speed_scale } => (text, speaker_id, speed_scale.to_bits()).hash(h),
        }
    }
}

/// 手元にある音素。
pub struct KnownPhonemes {
    pub phonemes: Vec<Phoneme>,
    /// 声を作った音素か。
    pub from_voice: bool,
}

/// 口パクの音素と読みを聞く client。背景 thread が 1 仕事につき 1 つ作る — 版を聞くのは最初の 1 回だけで、
/// キャッシュの鍵と歌い方をそこから決める。キャッシュは daw_plugin_host の合成と共有する。
pub struct VoicevoxClient {
    engine: Result<(Client, Identified)>,
    cache: VoiceVoxDiskCache,
}

impl VoicevoxClient {
    /// 失敗しない: エンジンが応答しなくても、最後に応答した版の鍵でキャッシュは引ける。
    #[must_use]
    pub fn open() -> Self {
        let dirs = AppDirs::production();
        let engine = http_client().and_then(|http| {
            let engine = identify(dirs.as_ref(), |path| get(&http, path))?;
            Ok((http, engine))
        });
        Self { engine, cache: VoiceVoxDiskCache::in_dirs(dirs.as_ref()) }
    }

    /// エンジンに聞けるか (応答しているか)。
    #[must_use]
    pub fn answers(&self) -> bool {
        self.answering().is_ok()
    }

    fn answering(&self) -> Result<(&Client, &EngineInfo)> {
        let (http, identified) = self.engine.as_ref().map_err(|e| anyhow::anyhow!("{e:#}"))?;
        Ok((http, identified.answering()?))
    }

    /// `voice` の音素のうち、エンジンに聞かずに分かるもの。先頭と末尾の無音 (`pau`) も含む (frame 0 起点)。拍への配置は
    /// `common::lipsync` が行う。
    ///
    /// 歌は、**その声を作ったクエリ** (合成が声と一緒に置く) から読む。無ければ前に別に聞いた答えで、こちらは子音の長さが
    /// 声と違うことがある ([`KnownPhonemes::from_voice`])。
    #[must_use]
    pub fn known_phonemes(&self, voice: &LipsyncVoice) -> Option<KnownPhonemes> {
        let (_, Identified { engine, .. }) = self.engine.as_ref().ok()?;
        match voice {
            LipsyncVoice::Sing { phrase, bpm, chunk_secs } => {
                let sung = key_for_sing_phrase(engine, phrase, *bpm, *chunk_secs);
                let (_, _, asked) = sing_question(engine, phrase, *bpm);
                [(sung, true), (asked, false)].into_iter().find_map(|(key, from_voice)| {
                    let phonemes = self.cache.load(key, CacheKind::Json, parse_sing_phonemes)?;
                    Some(KnownPhonemes { phonemes, from_voice })
                })
            }
            LipsyncVoice::Talk { text, speaker_id, speed_scale } => {
                let key = key_for_talk_query(engine, text, *speaker_id);
                let phonemes = self.cache.load(key, CacheKind::Json, |body| parse_talk_phonemes(body, *speed_scale))?;
                // 読み上げは、誰が聞いても同じ答え。
                Some(KnownPhonemes { phonemes, from_voice: true })
            }
        }
    }

    /// `voice` の音素をエンジンに聞く (声は作らせない)。`Ok(None)` = 断られた、`Err` = 届かない。
    pub fn ask_phonemes(&self, voice: &LipsyncVoice) -> Result<Option<Vec<Phoneme>>> {
        match voice {
            LipsyncVoice::Sing { phrase, bpm, .. } => {
                let (http, engine) = self.answering()?;
                let (teacher, score, key) = sing_question(engine, phrase, *bpm);
                let url = format!("{VOICEVOX_URL}/sing_frame_audio_query?speaker={teacher}");
                let request = http.post(url).header("Content-Type", "application/json").body(score);
                self.ask("sing_frame_audio_query", request, key, parse_sing_phonemes)
            }
            LipsyncVoice::Talk { text, speaker_id, speed_scale } => {
                self.ask_talk(text, *speaker_id, |body| parse_talk_phonemes(body, *speed_scale))
            }
        }
    }

    /// `docs/plan_daw_screen_mv.md` P5: `text` の読み (カタカナ、ポーズを除くモーラの `text` の連結)。
    /// 既定の talk 声で聞く (読みは声に依らない)。`Ok(None)` = 断られた、`Err` = 届かない。
    pub fn reading(&self, text: &str) -> Result<Option<String>> {
        if let Ok((_, Identified { engine, .. })) = &self.engine {
            let key = key_for_talk_query(engine, text, DEFAULT_TALK_SPEAKER_ID);
            if let Some(known) = self.cache.load(key, CacheKind::Json, parse_reading) {
                return Ok(Some(known));
            }
        }
        self.ask_talk(text, DEFAULT_TALK_SPEAKER_ID, parse_reading)
    }

    fn ask_talk<T>(
        &self,
        text: &str,
        speaker_id: u32,
        parse: impl Fn(&[u8]) -> Result<T>,
    ) -> Result<Option<T>> {
        let (http, engine) = self.answering()?;
        let key = key_for_talk_query(engine, text, speaker_id);
        let text = urlencoding_encode(text);
        let url = format!("{VOICEVOX_URL}/audio_query?speaker={speaker_id}&text={text}");
        self.ask("audio_query", http.post(url), key, parse)
    }

    /// 計算を 1 本頼み、答えを `parse` で読む。読めた答えだけキャッシュに置く。読めない答えは、断られたのと同じに扱う。
    fn ask<T>(
        &self,
        what: &str,
        request: RequestBuilder,
        key: CacheKey,
        parse: impl Fn(&[u8]) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(body) = send(what, request.timeout(ENGINE_WORK_TIMEOUT))? else {
            return Ok(None);
        };
        let answer = parse(body.as_bytes())
            .inspect(|_| self.cache.put(key, CacheKind::Json, body.as_bytes()))
            .inspect_err(|e| tracing::warn!(what, error = %format!("{e:#}"), "VOICEVOX の答えが読めない"));
        Ok(answer.ok())
    }
}

/// フレーズ 1 つの問い合わせ: 歌い方・楽譜・答えの鍵。塊に 1 つだけ入れるのと同じ形 = 端の余白が声の WAV と同じなので、
/// frame 0 の位置も揃う。
fn sing_question(engine: &EngineInfo, phrase: &Phrase, bpm: f32) -> (u32, String, CacheKey) {
    let teacher = engine.teacher_for(phrase.speaker_id);
    let score = build_chunk_query(std::slice::from_ref(phrase), bpm).json;
    let key = key_for_sing_query(engine, teacher, &score);
    (teacher, score, key)
}

fn parse_sing_phonemes(body: &[u8]) -> Result<Vec<Phoneme>> {
    Ok(FrameQuery::parse(body)?.phonemes())
}

fn parse_reading(body: &[u8]) -> Result<String> {
    let json: serde_json::Value = serde_json::from_slice(body).context("parsing audio_query JSON")?;
    let phrases = json["accent_phrases"].as_array().context("audio_query response has no accent_phrases")?;
    Ok(phrases
        .iter()
        .filter_map(|p| p["moras"].as_array())
        .flatten()
        .filter_map(|m| m["text"].as_str())
        .collect())
}

/// `/audio_query` 応答 JSON (`accent_phrases[].moras[]` + post phoneme length + pause_mora)
/// を `Vec<Phoneme>` へ変換する純粋関数。各モーラは子音 (あれば) + 母音の 2 phoneme に展開し、
/// 長さ (秒) を `FRAME_RATE` × `1/speed` で frame へ。末尾に `postPhonemeLength` 由来の
/// `pau` を置く。
///
/// 先頭 pau は **応答の `prePhonemeLength` を使わない**。合成側 (`talk_synthesis_body`) が
/// [`common::voicevox::TALK_PRE_PHONEME_LENGTH`] (= 0) で必ず上書きするので、実際に鳴る
/// wav の先頭無音は `talk_pre_silence_frames` が返す量 (= 現行 0 frame) だけ。応答の値
/// (engine 既定 0.1s) をそのまま信じると口が音声より遅れる (r.md #39 付随 (a))。
fn parse_talk_phonemes(body: &[u8], speed_scale: f32) -> Result<Vec<Phoneme>> {
    let json: serde_json::Value = serde_json::from_slice(body).context("parsing audio_query JSON")?;
    let speed = f64::from(speed_scale).max(0.01);
    let sec_to_frames = |s: f64| -> u32 { (s / speed * FRAME_RATE).round().max(0.0) as u32 };
    let pause = |frame_length: u32| Phoneme { phoneme: REST_PHONEME.into(), frame_length };

    let mut out: Vec<Phoneme> = Vec::new();
    // 先頭 pau (合成時に注入する prePhonemeLength 由来。0 frame なら置かない)。
    let pre_frames = talk_pre_silence_frames(speed_scale);
    if pre_frames > 0 {
        out.push(pause(pre_frames));
    }

    let phrases = json["accent_phrases"].as_array().context("audio_query response has no accent_phrases")?;
    for phrase in phrases {
        if let Some(moras) = phrase["moras"].as_array() {
            for mora in moras {
                if let Some(cons) = mora["consonant"].as_str() {
                    let len = mora["consonant_length"].as_f64().unwrap_or(0.0);
                    out.push(Phoneme { phoneme: cons.to_string(), frame_length: sec_to_frames(len) });
                }
                let vowel = mora["vowel"].as_str().unwrap_or("");
                if !vowel.is_empty() {
                    let len = mora["vowel_length"].as_f64().unwrap_or(0.0);
                    out.push(Phoneme { phoneme: vowel.to_string(), frame_length: sec_to_frames(len) });
                }
            }
        }
        // accent_phrase 間のポーズ (pause_mora、vowel は通常 "pau")。
        if let Some(mora) = phrase["pause_mora"].as_object() {
            let len = mora.get("vowel_length").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
            out.push(pause(sec_to_frames(len)));
        }
    }

    // 末尾 pau (postPhonemeLength)。
    let post = json["postPhonemeLength"].as_f64().unwrap_or(0.1);
    out.push(pause(sec_to_frames(post)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_talk_phonemes_expands_moras_with_pauses() {
        // 「コ」(k+o) + 句間ポーズ + 「ン」(N)。前後 0.1s の pau 付き。
        let body = r#"{
          "accent_phrases":[
            {"moras":[{"text":"コ","consonant":"k","consonant_length":0.05,"vowel":"o","vowel_length":0.1,"pitch":5.5}],
             "accent":1,
             "pause_mora":{"text":"、","consonant":null,"consonant_length":null,"vowel":"pau","vowel_length":0.3,"pitch":0.0}},
            {"moras":[{"text":"ン","consonant":null,"consonant_length":null,"vowel":"N","vowel_length":0.15,"pitch":5.0}],
             "accent":1,"pause_mora":null}
          ],
          "prePhonemeLength":0.1,"postPhonemeLength":0.1
        }"#;
        let ph = parse_talk_phonemes(body.as_bytes(), 1.0).unwrap();
        let syms: Vec<&str> = ph.iter().map(|p| p.phoneme.as_str()).collect();
        // r.md #39: 先頭 pau は出ない (合成側が prePhonemeLength=0 を注入するため)。
        assert_eq!(syms, vec!["k", "o", "pau", "N", "pau"]);
        // frame_length = 秒 × FRAME_RATE。
        assert_eq!(ph[0].frame_length, (0.05 * FRAME_RATE).round() as u32);
        assert_eq!(ph[1].frame_length, (0.1 * FRAME_RATE).round() as u32);
        assert_eq!(ph[2].frame_length, (0.3 * FRAME_RATE).round() as u32);
        // 末尾 pau は engine 既定 (postPhonemeLength=0.1) のまま。
        assert_eq!(ph[4].frame_length, (0.1 * FRAME_RATE).round() as u32);
    }

    #[test]
    fn parse_talk_phonemes_ignores_response_pre_phoneme_length() {
        // 応答が 0.1s と言っていても、実際に鳴る wav は先頭無音 0 (合成側が上書き)。
        // 口パクは wav 側に合わせる = 先頭 pau を作らない (r.md #39 付随 (a))。
        let body = r#"{"accent_phrases":[{"moras":[{"text":"ア","consonant":null,"consonant_length":null,"vowel":"a","vowel_length":0.2,"pitch":5.0}],"accent":1,"pause_mora":null}],"prePhonemeLength":0.1,"postPhonemeLength":0.0}"#;
        for speed in [0.5f32, 1.0, 1.5] {
            let ph = parse_talk_phonemes(body.as_bytes(), speed).unwrap();
            assert_eq!(
                ph.first().map(|p| p.phoneme.as_str()),
                Some("a"),
                "speed={speed}: 先頭は最初の音素そのもの"
            );
        }
    }

    #[test]
    fn parse_talk_phonemes_divides_length_by_speed() {
        let body = r#"{"accent_phrases":[{"moras":[{"text":"ア","consonant":null,"consonant_length":null,"vowel":"a","vowel_length":0.2,"pitch":5.0}],"accent":1,"pause_mora":null}],"prePhonemeLength":0.0,"postPhonemeLength":0.0}"#;
        let ph = parse_talk_phonemes(body.as_bytes(), 2.0).unwrap();
        let a = ph.iter().find(|p| p.phoneme == "a").expect("vowel a present");
        // speed 2.0 → 長さ半分。
        assert_eq!(a.frame_length, (0.2 / 2.0 * FRAME_RATE).round() as u32);
    }

    /// 実 engine で `/speakers` (talk 声一覧) が取れること。
    #[test]
    #[ignore = "requires a running VOICEVOX engine at localhost:50021"]
    fn fetch_speakers_against_real_engine() {
        let speakers = fetch_speakers().expect("fetch /speakers");
        assert!(!speakers.is_empty(), "engine returns talk speakers");
        assert!(
            speakers.iter().any(|s| !s.styles.is_empty()),
            "at least one speaker has styles"
        );
    }
}
