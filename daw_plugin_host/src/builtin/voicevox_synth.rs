//! VOICEVOX エンジンとの HTTP と、返ってきた WAV の decode。
//!
//! 合成を頼むのはこのプロセスだけ (声の一覧と口パクの問い合わせは `daw_gui::voicevox_client`)。何を描くかは
//! [`super::voicevox_render`]、いつ描くかは [`super::voicevox_synth_thread`] が決める。楽譜とクエリの形・キャッシュの鍵は
//! 両プロセスで使うので `common::voicevox*` にある。
//!
//! 計算はどれも [`Engine::answer`] を通す: キャッシュを引く → 無ければ順番を待って頼む → 確かめてキャッシュに置く。
//!
//! すべて blocking (合成の thread と、鍵盤プレビューの thread から呼ぶ)。

use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Map, Value, json};

use common::app_dirs::AppDirs;
use common::model::TalkParams;
use common::voicevox::{
    ENGINE_WORK_TIMEOUT, OUTPUT_SAMPLE_RATE, TALK_PRE_PHONEME_LENGTH, VOICEVOX_URL, urlencoding_encode,
};
use common::voicevox_cache::{CacheKey, CacheKind, VoiceVoxDiskCache, key_for_sing_query, key_for_talk_query};
use common::voicevox_engine_info::{EngineInfo, Identified, identify};
use common::voicevox_frame_query::FrameQuery;

/// 描き終えられなかった理由。どちらも、同じ入力をもう一度描けば続きから描ける (済んだ分はキャッシュにある)。
#[derive(Debug)]
pub enum Unfinished {
    /// エンジンに届かない (まだ立ち上がっていない / 落ちた / timeout)。
    Unreachable(anyhow::Error),
    /// もう要らなくなったので、返事を待たずに抜けた。
    Abandoned,
}

/// 声が 1 つ得られなかった理由。
#[derive(Debug)]
pub enum SynthError {
    /// エンジンが断った (同じ入力では、何度頼んでも同じ)。中身は UI に出せる短い理由。
    Rejected(String),
    Unfinished(Unfinished),
}

impl From<Unfinished> for SynthError {
    fn from(e: Unfinished) -> Self {
        Self::Unfinished(e)
    }
}

impl std::fmt::Display for Unfinished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(e) => write!(f, "engine unreachable: {e:#}"),
            Self::Abandoned => write!(f, "abandoned"),
        }
    }
}

impl std::fmt::Display for SynthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(reason) => write!(f, "rejected: {reason}"),
            Self::Unfinished(e) => write!(f, "{e}"),
        }
    }
}

/// VOICEVOX のエラー応答から、UI にそのまま出せる短い理由を作る。
///
/// - 4xx はエンジンが理由を書いてくる: 歌詞などが不正なら `{"detail":"…"}`、無い声なら `{"message":"…"}` (0.27 から。
///   0.25 は 500)。どちらでもなければ body の先頭 200 文字。
/// - 5xx はエンジンの中で例外が出た形で、body は `Internal Server Error` だけ (GPU のメモリ不足もこれ)。本当の理由は
///   エンジンの標準エラーにしか出ない。
fn reject_detail(status: StatusCode, body: &str) -> String {
    if status.is_server_error() {
        return "エンジンの失敗 (GPU のメモリ不足など)".into();
    }
    let reason = serde_json::from_str::<Value>(body).ok().and_then(|v| {
        ["detail", "message"].iter().find_map(|k| v.get(k)?.as_str().map(str::to_owned))
    });
    let reason = reason.unwrap_or_else(|| body.to_owned());
    if reason.is_empty() {
        return status.to_string();
    }
    reason.chars().take(200).collect()
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

/// 版を聞く GET の timeout (エンジンが応答しているかを確かめるだけなので短い)。
const ENGINE_INFO_TIMEOUT: Duration = Duration::from_secs(3);

/// 返事を待つ間、もう要らなくなっていないかを見る間隔。
const ABANDON_POLL: Duration = Duration::from_millis(50);

/// 返事の本文の上限 (15 秒のフレーズの WAV で 1.4 MB)。
const MAX_REPLY_BYTES: u64 = 256 * 1024 * 1024;

/// エンジンが計算に答えた数 (全トラックの合計)。
static ANSWERS: LazyLock<Arc<AtomicU64>> = LazyLock::new(Arc::default);

/// [`ANSWERS`]。合成の完了を待つ側は、これが進んでいる間は打ち切らない — エンジンは 1 本ずつしか計算しないので、ほかの
/// トラックの計算が進んでいるなら、自分の番もいずれ来る。
pub fn answers() -> Arc<AtomicU64> {
    Arc::clone(&ANSWERS)
}

/// client は process で 1 つを使い回す (作るたびに証明書を読み直す)。timeout は 1 本ごとに付ける。
fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = Client::builder().build().context("HTTP client を作れない")?;
    Ok(CLIENT.get_or_init(|| client))
}

/// HTTP を 1 本やり取りする。
fn exchange(request: RequestBuilder) -> Result<(StatusCode, Vec<u8>)> {
    let reply = request.send().context("VOICEVOX request failed")?;
    let status = reply.status();
    let mut body = Vec::new();
    reply.take(MAX_REPLY_BYTES).read_to_end(&mut body).context("reading the VOICEVOX reply")?;
    anyhow::ensure!((body.len() as u64) < MAX_REPLY_BYTES, "VOICEVOX の返事が長すぎる");
    Ok((status, body))
}

/// `work` を専用の thread で回し、終わるのを待つ。`turn` があれば、順番を取ってから始める。
///
/// 0.27 の歌のクエリは 1 本に数秒掛かり、`reqwest::blocking` は途中でやめられない。要らなくなったとき (`abandoned`) に
/// 待たされないよう、抜けるときは thread を置いていく: 順番を待っているだけなら始めずに終わり、始めたものは最後まで
/// 回る (答えは `work` がキャッシュに置く)。
fn in_turn<T: Send + 'static>(
    turn: Option<&'static Mutex<()>>,
    abandoned: &dyn Fn() -> bool,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Unfinished> {
    if abandoned() {
        return Err(Unfinished::Abandoned);
    }
    let (tx, rx) = mpsc::channel();
    let run = move || {
        let _turn = turn.map(|t| t.lock().unwrap_or_else(PoisonError::into_inner));
        // 始める前に 1 度送る: 失敗したら、もう誰も待っていない。
        if tx.send(None).is_ok() {
            let _ = tx.send(Some(work()));
        }
    };
    let spawned = std::thread::Builder::new().name("voicevox-http".into()).spawn(run);
    spawned.map_err(|e| Unfinished::Unreachable(e.into()))?;
    loop {
        match rx.recv_timeout(ABANDON_POLL) {
            Ok(Some(done)) => return Ok(done),
            Err(e @ mpsc::RecvTimeoutError::Disconnected) => return Err(Unfinished::Unreachable(e.into())),
            Ok(None) | Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if abandoned() {
            return Err(Unfinished::Abandoned);
        }
    }
}

// ---------------------------------------------------------------------------
// エンジン
// ---------------------------------------------------------------------------

/// エンジンへの頼み方。
#[derive(Clone)]
pub struct EngineLink {
    url: String,
    dirs: Option<AppDirs>,
    cache: VoiceVoxDiskCache,
    /// 計算 1 本の timeout。
    timeout: Duration,
    /// 頼む順番 (`None` = 待たずに頼む)。
    turn: Option<&'static Mutex<()>>,
}

impl EngineLink {
    /// 歌と読み上げの合成。
    pub fn for_song() -> Self {
        /// 全トラックで 1 つ。エンジンは 1 本ずつしか計算せず、頼んだ計算は取り消せない。トラックの数だけ同時に頼んでも
        /// 速くならず、要らなくなった計算が増えて、次の合成がその後ろで待たされる。
        static TURN: Mutex<()> = Mutex::new(());
        Self::new(VOICEVOX_URL, AppDirs::production(), ENGINE_WORK_TIMEOUT, Some(&TURN))
    }

    /// 鍵盤プレビュー。順番は待たない (歌の合成の列に並ぶと、鍵を離した後まで鳴らない)。遅れて届いても鳴らす相手が
    /// 居ないので、短く切る。
    pub fn for_key_preview() -> Self {
        Self::new(VOICEVOX_URL, AppDirs::production(), Duration::from_secs(10), None)
    }

    /// 起動中の本物のエンジンに、キャッシュを使わずに頼む (`#[ignore]` の検査用。前の回の答えを拾わない)。
    #[cfg(test)]
    pub(super) fn real_without_cache() -> Self {
        Self::new(VOICEVOX_URL, None, ENGINE_WORK_TIMEOUT, None)
    }

    pub(super) fn new(
        url: &str,
        dirs: Option<AppDirs>,
        timeout: Duration,
        turn: Option<&'static Mutex<()>>,
    ) -> Self {
        let cache = VoiceVoxDiskCache::in_dirs(dirs.as_ref());
        Self { url: url.to_owned(), dirs, cache, timeout, turn }
    }
}

/// エンジンに頼む計算 1 本 (`POST path`)。
struct Compute {
    path: String,
    /// 送る JSON。
    body: Option<String>,
}

/// 仕事 1 回ぶんのエンジン。始めに版を確かめ、キャッシュの鍵も HTTP もこれ 1 つから取る — 別々に取ると、ある版の鍵で
/// 別の版の歌を置いてしまう。
pub struct Engine<'a> {
    link: &'a EngineLink,
    identified: Identified,
    /// この仕事が、もう要らなくなったか。
    abandoned: &'a dyn Fn() -> bool,
}

impl<'a> Engine<'a> {
    /// エンジンに版を聞く。応答が無ければ最後に応答したエンジンで代え (キャッシュにある歌は鳴らせる)、それも無ければ
    /// `Unreachable`。
    pub fn identify(link: &'a EngineLink, abandoned: &'a dyn Fn() -> bool) -> Result<Self, Unfinished> {
        let identified = identify(link.dirs.as_ref(), |path| {
            let request = client()?.get(format!("{}{path}", link.url)).timeout(ENGINE_INFO_TIMEOUT);
            let reply = in_turn(None, abandoned, move || exchange(request));
            let (status, body) = reply.map_err(|e| anyhow::anyhow!("{e}"))??;
            anyhow::ensure!(status.is_success(), "{path} returned {status}");
            Ok(String::from_utf8(body)?)
        });
        if abandoned() {
            return Err(Unfinished::Abandoned);
        }
        Ok(Self { link, identified: identified.map_err(Unfinished::Unreachable)?, abandoned })
    }

    /// キャッシュの鍵と歌い方を決める版。
    #[must_use]
    pub fn info(&self) -> &EngineInfo {
        &self.identified.engine
    }

    /// いま応答しているエンジンに聞けたか (`false` = 最後に応答したエンジンで代えている。計算は頼めない)。
    #[must_use]
    pub fn confirmed(&self) -> bool {
        self.identified.unconfirmed.is_none()
    }

    /// この仕事が要らなくなっていたら `Err`。
    pub fn still_wanted(&self) -> Result<(), Unfinished> {
        if (self.abandoned)() { Err(Unfinished::Abandoned) } else { Ok(()) }
    }

    /// キャッシュにある声。
    #[must_use]
    pub fn cached_voice(&self, key: CacheKey) -> Option<Vec<f32>> {
        self.link.cache.load(key, CacheKind::Wav, decode_wav)
    }

    /// 歌手 `singer_id` が楽譜 `score` を歌うときのクエリ (`/sing_frame_audio_query`)。
    pub fn sing_query(&self, singer_id: u32, score: &str) -> Result<FrameQuery, SynthError> {
        let teacher = self.info().teacher_for(singer_id);
        self.answer(key_for_sing_query(self.info(), teacher, score), CacheKind::Json, FrameQuery::parse, || {
            let path = format!("/sing_frame_audio_query?speaker={teacher}");
            Ok(Compute { path, body: Some(score.to_owned()) })
        })
    }

    /// 歌手 `singer_id` の歌声 (`/frame_synthesis`)。`query` はキャッシュに無いときだけ呼ぶ。
    pub fn sing(
        &self,
        key: CacheKey,
        singer_id: u32,
        query: impl FnOnce() -> Result<FrameQuery, SynthError>,
    ) -> Result<Vec<f32>, SynthError> {
        self.answer(key, CacheKind::Wav, decode_wav, || {
            let path = format!("/frame_synthesis?speaker={singer_id}");
            Ok(Compute { path, body: Some(query()?.into_synthesis_body()) })
        })
    }

    /// 読み上げの声 (`/audio_query` → `/synthesis`)。
    pub fn speak(
        &self,
        key: CacheKey,
        text: &str,
        speaker_id: u32,
        scales: &TalkParams,
    ) -> Result<Vec<f32>, SynthError> {
        self.answer(key, CacheKind::Wav, decode_wav, || {
            let query_key = key_for_talk_query(self.info(), text, speaker_id);
            let query = self.answer(query_key, CacheKind::Json, parse_talk_query, || {
                let text = urlencoding_encode(text);
                Ok(Compute { path: format!("/audio_query?speaker={speaker_id}&text={text}"), body: None })
            })?;
            let path = format!("/synthesis?speaker={speaker_id}");
            Ok(Compute { path, body: Some(talk_synthesis_body(query, scales)) })
        })
    }

    /// 答え 1 つ: キャッシュにあればそれを、無ければ `ask` の計算を頼んで置く。`parse` を通らない答えは採らない。
    ///
    /// 声には、頼んだクエリも同じ鍵で添える (口パクが、その声の音素で口を動かす)。
    fn answer<T: Send + 'static>(
        &self,
        key: CacheKey,
        kind: CacheKind,
        parse: fn(&[u8]) -> Result<T>,
        ask: impl FnOnce() -> Result<Compute, SynthError>,
    ) -> Result<T, SynthError> {
        if let Some(hit) = self.link.cache.load(key, kind, parse) {
            return Ok(hit);
        }
        self.identified.answering().map_err(Unfinished::Unreachable)?;
        let Compute { path, body } = ask()?;
        let mut request = client()
            .map_err(Unfinished::Unreachable)?
            .post(format!("{}{path}", self.link.url))
            .timeout(self.link.timeout);
        if let Some(json) = &body {
            request = request.header("Content-Type", "application/json").body(json.clone());
        }
        let cache = self.link.cache.clone();
        in_turn(self.link.turn, self.abandoned, move || {
            // 順番を待つ間に、同じ楽譜の別のトラックや、前に置いていった自分の答えが届いているかもしれない。
            if let Some(hit) = cache.load(key, kind, parse) {
                return Ok(hit);
            }
            let asked = Instant::now();
            let (status, reply) = exchange(request).map_err(Unfinished::Unreachable)?;
            ANSWERS.fetch_add(1, Ordering::SeqCst);
            // query string は読み上げる文を含むので、log には載せない。
            let what = path.split('?').next().unwrap_or(&path);
            let ms = asked.elapsed().as_millis();
            if !status.is_success() {
                let text = String::from_utf8_lossy(&reply);
                let preview: String = text.chars().take(300).collect();
                tracing::warn!(what, %status, ms, body = %preview, "VOICEVOX エンジンがエラーを返した");
                return Err(SynthError::Rejected(reject_detail(status, &text)));
            }
            tracing::info!(what, ms, "VOICEVOX エンジンが答えた");
            let answer = parse(&reply).map_err(|e| SynthError::Rejected(format!("{e:#}")))?;
            if let (CacheKind::Wav, Some(query)) = (kind, &body) {
                cache.put(key, CacheKind::Json, query.as_bytes());
            }
            cache.put(key, kind, &reply);
            Ok(answer)
        })?
    }
}

/// `/audio_query` の答え。中身はエンジンに返すだけなので、object であることだけ確かめる。
fn parse_talk_query(body: &[u8]) -> Result<Map<String, Value>> {
    serde_json::from_slice(body).context("parsing the /audio_query reply")
}

/// 読み上げのクエリに、クリップの話速 / 音高 / 抑揚 / 音量を当てた `/synthesis` の本文。
///
/// r.md #39: `prePhonemeLength` を [`TALK_PRE_PHONEME_LENGTH`] (= 0) で**必ず上書き**する。エンジンの既定 (0.1 秒) の
/// ままだと WAV の先頭に話速で伸び縮みする無音が入り、「クリップの位置 = 発話の始まり」が ±100 ms 動く。無音を推定して
/// 差し引くのではなく、そもそも作らない。`postPhonemeLength` は語尾の余韻なので触らない。
fn talk_synthesis_body(mut query: Map<String, Value>, scales: &TalkParams) -> String {
    let edits = [
        ("prePhonemeLength", json!(TALK_PRE_PHONEME_LENGTH)),
        ("speedScale", json!(scales.speed_scale)),
        ("pitchScale", json!(scales.pitch_scale)),
        ("intonationScale", json!(scales.intonation_scale)),
        ("volumeScale", json!(scales.volume_scale)),
        ("outputSamplingRate", json!(OUTPUT_SAMPLE_RATE)),
    ];
    query.extend(edits.map(|(name, value)| (name.to_owned(), value)));
    Value::Object(query).to_string()
}

/// エンジンの WAV を mono の f32 にする。どの声も [`OUTPUT_SAMPLE_RATE`] で頼むので、ほかの rate は採らない (曲の上の
/// 位置がずれる)。
fn decode_wav(data: &[u8]) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::new(Cursor::new(data)).context("parsing the WAV header")?;
    let spec = reader.spec();
    anyhow::ensure!(spec.sample_rate == OUTPUT_SAMPLE_RATE, "WAV の sample rate が {} Hz", spec.sample_rate);
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            reader.samples::<i16>().map(|s| s.map(|v| f32::from(v) / 32768.0)).collect::<Result<_, _>>()
        }
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>(),
    }
    .context("reading the WAV samples")?;
    let channels = usize::from(spec.channels.max(1));
    let mono: Vec<f32> =
        samples.chunks(channels).map(|frame| frame.iter().sum::<f32>() / channels as f32).collect();
    anyhow::ensure!(!mono.is_empty() && mono.iter().all(|s| s.is_finite()), "WAV に鳴らせる音が無い");
    Ok(mono)
}

#[cfg(test)]
mod tests {
    use super::super::voicevox_fake_engine::{FakeEngine, wav};
    use super::*;

    /// 別の rate の WAV をそのまま並べると、歌の速さと高さが変わる。
    #[test]
    fn a_voice_at_another_sample_rate_is_refused() {
        let voice = [0.5; 32];
        assert_eq!(decode_wav(&wav(&voice, OUTPUT_SAMPLE_RATE)).unwrap(), voice);
        assert!(decode_wav(&wav(&voice, 24_000)).is_err());
    }

    #[test]
    fn talk_params_replace_the_engine_defaults() {
        let query = r#"{"accent_phrases":[{"moras":[]}],"speedScale":1.0,"pitchScale":0.0,"intonationScale":1.0,"volumeScale":1.0,"prePhonemeLength":0.1,"postPhonemeLength":0.1,"outputSamplingRate":24000}"#;
        let scales =
            TalkParams { speed_scale: 1.5, pitch_scale: 0.25, intonation_scale: 0.75, volume_scale: 1.25 };
        let body = talk_synthesis_body(parse_talk_query(query.as_bytes()).unwrap(), &scales);
        let got: Value = serde_json::from_str(&body).unwrap();
        let want = json!({
            "accent_phrases": [{"moras": []}],
            "speedScale": 1.5, "pitchScale": 0.25, "intonationScale": 0.75, "volumeScale": 1.25,
            // r.md #39: 先頭の無音は 0。語尾の余韻はエンジンの既定のまま。
            "prePhonemeLength": 0.0, "postPhonemeLength": 0.1,
            "outputSamplingRate": OUTPUT_SAMPLE_RATE,
        });
        assert_eq!(got, want);
    }

    /// 理由はエンジンの返し方ごとに場所が違う。5xx の `Internal Server Error` を理由として見せない。
    #[test]
    fn reject_detail_reads_every_error_shape() {
        assert_eq!(reject_detail(StatusCode::BAD_REQUEST, r#"{"detail":"lyricが不正です: ー"}"#), "lyricが不正です: ー");
        assert_eq!(reject_detail(StatusCode::UNPROCESSABLE_ENTITY, r#"{"message":"無い声"}"#), "無い声");
        assert_eq!(reject_detail(StatusCode::NOT_FOUND, "plain"), "plain");
        assert_eq!(reject_detail(StatusCode::NOT_FOUND, ""), "404 Not Found");
        let internal = reject_detail(StatusCode::INTERNAL_SERVER_ERROR, r#"{"detail":"Internal Server Error"}"#);
        assert!(internal.contains("メモリ不足"), "{internal}");
    }

    /// 要らなくなったら、返事を待たずに抜ける。頼んだ計算の答えはキャッシュに残り、順番を待っていただけのものは頼まない。
    #[test]
    fn abandoning_keeps_the_answer_and_never_asks_the_rest() {
        let fake = FakeEngine::start();
        let link = fake.link();
        let abandoned = std::sync::atomic::AtomicBool::new(false);
        let score = |key: u32| format!(r#"{{"notes":[{{"key":{key},"frame_length":9,"lyric":"ら"}}]}}"#);
        let ask = |key: u32| {
            let is_abandoned = || abandoned.load(Ordering::SeqCst);
            Engine::identify(&link, &is_abandoned)?.sing_query(6000, &score(key))
        };
        fake.answer_only(0);
        std::thread::scope(|s| {
            let asked = s.spawn(|| ask(60));
            fake.wait_until_asked(1);
            let queued = s.spawn(|| ask(61));
            std::thread::sleep(2 * ABANDON_POLL);
            assert!(!asked.is_finished() && !queued.is_finished(), "要るのに抜けた");
            abandoned.store(true, Ordering::SeqCst);
            for waiting in [asked, queued] {
                let got = waiting.join().expect("join");
                assert!(matches!(got, Err(SynthError::Unfinished(Unfinished::Abandoned))), "{got:?}");
            }
        });
        abandoned.store(false, Ordering::SeqCst);
        fake.release();
        ask(60).expect("前に頼んだ答え");
        ask(61).expect("改めて頼んだ答え");
        let bodies: Vec<String> = fake.asked().into_iter().map(|(_, body)| body).collect();
        assert_eq!(bodies, [score(60), score(61)]);
    }

    /// 実 VOICEVOX engine に対する読み上げの統合テスト。engine (localhost:50021) が要るので通常の `cargo test` では無視。
    #[test]
    #[ignore = "requires a running VOICEVOX engine at localhost:50021"]
    fn talk_synth_against_real_engine_produces_audio() {
        let link = EngineLink::real_without_cache();
        let engine = Engine::identify(&link, &|| false).expect("engine");
        let (text, speaker_id) = ("こんにちは。テストです。", common::voicevox::DEFAULT_TALK_SPEAKER_ID);
        let scales = TalkParams::default();
        let key = common::voicevox_cache::key_for_talk(engine.info(), text, speaker_id, &scales);
        let samples = engine.speak(key, text, speaker_id, &scales).expect("talk synth against real engine");
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        assert!(rms > 0.001, "synthesized talk audio is non-silent (rms={rms})");
    }
}
