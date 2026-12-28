//! 検査用の VOICEVOX エンジン。合成が使う path にだけ、0.27 と同じ形で答える。

use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use common::app_dirs::{AppDirs, IsolatedAppDirs};
use common::voicevox::OUTPUT_SAMPLE_RATE;

use super::voicevox_synth::EngineLink;

struct State {
    /// `/version` の答え。`None` = まだ立ち上がっていない。
    version: Option<&'static str>,
    /// 声の sample の値。
    level: f32,
    /// この歌詞のある楽譜は断る。
    refused: &'static str,
    /// 計算は、受けた順にこの本数まで返事をする。
    answers: usize,
    /// 計算の接続を、返事をせずに切る。
    broken: bool,
    /// 受けた計算 (path と本文)。
    asked: Vec<(String, String)>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state());
        self.changed.notify_all();
    }
}

pub(super) struct FakeEngine {
    shared: Arc<Shared>,
    url: String,
    dirs: IsolatedAppDirs,
    turn: &'static Mutex<()>,
}

impl FakeEngine {
    /// 版 "a"・声の大きさ 0.25・何も断らないエンジンを起こす。
    pub(super) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let state = State {
            version: Some("a"),
            level: 0.25,
            refused: "",
            answers: usize::MAX,
            broken: false,
            asked: Vec::new(),
        };
        let shared = Arc::new(Shared { state: Mutex::new(state), changed: Condvar::new() });
        let serving = Arc::clone(&shared);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = Arc::clone(&serving);
                std::thread::spawn(move || serve(&shared, stream));
            }
        });
        let dirs = IsolatedAppDirs::create("fake_engine").expect("dirs");
        Self { shared, url, dirs, turn: Box::leak(Box::default()) }
    }

    /// このエンジンへの頼み方。どの呼び出しも、同じ置き場と同じ順番を使う。
    pub(super) fn link(&self) -> EngineLink {
        EngineLink::new(&self.url, Some(self.dirs().clone()), Duration::from_secs(30), Some(self.turn))
    }

    /// 声のキャッシュと、最後に応答したエンジンの記録の置き場。
    pub(super) fn dirs(&self) -> &AppDirs {
        self.dirs.dirs()
    }

    /// 別の版に入れ替える。
    pub(super) fn upgrade(&self, version: &'static str, level: f32, refused: &'static str) {
        self.shared.change(|s| (s.version, s.level, s.refused) = (Some(version), level, refused));
    }

    /// 落とす ([`Self::upgrade`] で戻る)。
    pub(super) fn down(&self) {
        self.shared.change(|s| s.version = None);
    }

    /// これから受ける計算は、始めの `count` 本だけ返事をし、残りは待たせる ([`Self::release`] まで)。
    pub(super) fn answer_only(&self, count: usize) {
        self.shared.change(|s| s.answers = s.asked.len() + count);
    }

    pub(super) fn release(&self) {
        self.shared.change(|s| s.answers = usize::MAX);
    }

    /// 版には答えるのに、計算の接続は返事をせずに切るようにする / 戻す。
    pub(super) fn break_off(&self, broken: bool) {
        self.shared.change(|s| s.broken = broken);
    }

    /// 受けた計算 (path と本文)。
    pub(super) fn asked(&self) -> Vec<(String, String)> {
        self.shared.state().asked.clone()
    }

    /// 計算を `count` 本受けるまで待つ。
    pub(super) fn wait_until_asked(&self, count: usize) {
        wait_until(|| self.asked().len() >= count);
    }
}

/// `done` が成り立つまで待つ。
pub(super) fn wait_until(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "10 秒待っても成り立たない");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 1 本答える (接続は使い回さない)。
fn serve(shared: &Shared, mut stream: TcpStream) {
    let Some((path, body)) = read_request(&stream) else { return };
    let Some((status, reply)) = reply(shared, &path, body) else { return };
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len());
    // 待っていた相手が先に抜けていることがある。
    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&reply));
}

fn read_request(stream: &TcpStream) -> Option<(String, String)> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let path = line.split(' ').nth(1)?.to_owned();
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        let Some((name, value)) = line.split_once(':') else { break };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((path, String::from_utf8(body).ok()?))
}

/// `None` = 返事をせずに切る。
fn reply(shared: &Shared, path: &str, body: String) -> Option<(&'static str, Vec<u8>)> {
    let ok = |value: Value| Some(("200 OK", value.to_string().into_bytes()));
    let endpoint = path.split('?').next().unwrap_or(path);
    let version = shared.state().version;
    match (endpoint, version) {
        ("/version", Some(version)) => return ok(json!(version)),
        ("/core_versions", Some(_)) => return ok(json!(["core"])),
        ("/singers", Some(_)) => return ok(json!([])),
        ("/version" | "/core_versions" | "/singers", None) => {
            return Some(("503 Service Unavailable", Vec::new()));
        }
        _ => {}
    }
    let request: Value = serde_json::from_str(&body).unwrap_or_default();
    let mut turn = 0;
    shared.change(|s| {
        turn = s.asked.len();
        s.asked.push((path.to_owned(), body));
    });
    let waited = shared.changed.wait_while(shared.state(), |s| turn >= s.answers);
    let state = waited.unwrap_or_else(PoisonError::into_inner);
    if state.broken {
        return None;
    }
    match endpoint {
        "/sing_frame_audio_query" => {
            let notes = request["notes"].as_array().expect("notes");
            if notes.iter().any(|n| !state.refused.is_empty() && n["lyric"] == state.refused) {
                let reason = json!({"detail": format!("lyricが不正です: {}", state.refused)});
                return Some(("400 Bad Request", reason.to_string().into_bytes()));
            }
            ok(frame_query(notes))
        }
        "/frame_synthesis" => {
            let audible = request["volume"].as_array().expect("volume");
            let frame = |v: &Value| [if v.as_f64() > Some(0.0) { state.level } else { 0.0 }; 512];
            Some(("200 OK", wav(&audible.iter().flat_map(frame).collect::<Vec<f32>>(), OUTPUT_SAMPLE_RATE)))
        }
        "/audio_query" => ok(json!({"accent_phrases": [], "outputSamplingRate": 24_000})),
        "/synthesis" => Some(("200 OK", wav(&vec![state.level; 24_000], OUTPUT_SAMPLE_RATE))),
        _ => Some(("404 Not Found", Vec::new())),
    }
}

/// 楽譜どおりの長さのクエリ (note は母音 1 つ)。
fn frame_query(notes: &[Value]) -> Value {
    let frames: u64 = notes.iter().map(|n| n["frame_length"].as_u64().expect("frame_length")).sum();
    let track = |value: f64| vec![value; frames as usize];
    let phonemes = notes.iter().map(|n| {
        let name = if n["key"].is_null() { "pau" } else { "a" };
        json!({"phoneme": name, "frame_length": n["frame_length"], "note_id": null, "seeding": {"seed": 1, "offset": 0}})
    });
    json!({
        "f0": track(220.0), "volume": track(0.5), "tension": track(0.0),
        "phonemes": phonemes.collect::<Vec<_>>(),
        "volumeScale": 1.0, "outputSamplingRate": 24_000, "outputStereo": false,
    })
}

pub(super) fn wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut out = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(&mut out, spec).expect("wav");
    for s in samples {
        writer.write_sample((s * 32768.0) as i16).expect("sample");
    }
    writer.finalize().expect("finalize");
    out.into_inner()
}
