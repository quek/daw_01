//! r.md #132 残件: **分割は切れ目を入れるだけ** — 分割前の 1 event を鳴らした出力と、分割後の片を並べて
//! 鳴らした出力が一致する。
//!
//! Song を組んで `compile_audio_schedule` → `render_audio_events` (live と書き出しが共有する経路) で
//! 鳴らし、分割は model の SSoT (`Song::cut_clip_contents` = 中身だけを切る、`Song::split_clip` = クリップごと割る) で入れる。
//! どの mode でも切り口に掛かる写像 (伸縮・warp・slice・テンポ変化・移調・逆再生・fade・フォルマント・
//! グローバルトランスポーズ) を 1 つずつ含める。
//!
//! 許容の根拠:
//! - **tape / slice 経路** (エンジンを通らない): **1 sample も違わない**。 読み位置は take の頭からの
//!   sample 数で決まり、Raw / Repitch の読み位置の積分器 (`TapeCursor`) も後ろの片が前の片の積分を
//!   そのまま引き継ぐ (`acquire_tape_cursor` の続き) ので、切り口で丸め直さない。
//! - **スペクトル経路** (Stretch / フォルマント / 移調): 片は前の片のストリームを **引き継ぐ**
//!   (`acquire_engine` の続き) ので、切り口で解析の履歴は切れない。 残る違いはエンジンへの 1 回の呼び出しが
//!   切り口で 2 回に分かれること — Signalsmith Stretch は 1 回の呼び出しの中で入出力を線形に対応させるので、
//!   呼び出しの切り方で出力が僅かに変わる。 これは分割と無関係に host の buffer 長でも同じだけ起きる
//!   (= エンジンが元々その精度でしか定義されない) ので、**同じ event を別の buffer 長で鳴らした差** を
//!   対照に測り、分割の差がその桁に収まることを見る。 prime し直した (= 引き継げなかった) 場合は切り口に
//!   解析窓ぶんの欠けが出て、対照の何十倍にもなる。

use super::*;
use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, BeatMarker, ClipKey, FadeEdge, Track};

pub(super) const ENGINE_SR: u32 = 48_000;
const BPM: f32 = 120.0;
pub(super) const ORIGIN: &str = "C:/split-fidelity/source.wav";

/// 位置で音色と振幅が変わるステレオ素材 (読み位置が 1 frame ずれても値が変わる)。
fn source(sample_rate: u32, frames: u64) -> Arc<AudioSourceBuffer> {
    let plane = |detune: f64| -> Vec<f32> {
        (0..frames)
            .map(|i| {
                let t = i as f64 / f64::from(sample_rate);
                let env = 0.2 + 0.7 * (i as f64 / frames as f64);
                let tone = (std::f64::consts::TAU * (220.0 + 180.0 * t) * detune * t).sin()
                    + 0.3 * (std::f64::consts::TAU * 1_330.0 * t).sin();
                (0.6 * env * tone) as f32
            })
            .collect()
    };
    Arc::new(AudioSourceBuffer::decoded(std::path::PathBuf::from(ORIGIN), sample_rate, vec![plane(1.0), plane(1.01)]))
}

/// 1 つの audio event を置いた曲の作り方。
pub(super) struct Scene {
    pub(super) event: AudioEvent,
    pub(super) source: Arc<AudioSourceBuffer>,
    /// テンポの直線変化 `(頭の BPM, 尻の BPM)`。
    pub(super) tempo: Option<(f64, f64)>,
    /// グローバルトランスポーズ (半音)。
    pub(super) transpose: i32,
}

impl Scene {
    pub(super) fn new(event: AudioEvent, source: Arc<AudioSourceBuffer>) -> Self {
        Self { event, source, tempo: None, transpose: 0 }
    }

    /// clip 1 つ (拍 0 から event 全体) に event 1 つの曲。
    pub(super) fn song(&self) -> Song {
        let transpose = i8::try_from(self.transpose).expect("移調は i8 に収まる");
        let mut song = Song { bpm: BPM, transpose, ..Song::default() };
        song.media.audio_sources.insert(
            1,
            AudioSource {
                path: AudioSourcePath::Absolute(std::path::PathBuf::from(ORIGIN)),
                sample_rate: self.source.sample_rate,
                channels: 2,
                frames: self.source.frames(),
                original_bpm: None,
                root_key: None,
            },
        );
        let event = AudioEvent { id: 1, source_id: 1, ..self.event.clone() };
        let len = event.event_start_in_clip_beats + event.event_length_beats;
        let content_id = song.alloc_content_id();
        song.clip_contents
            .insert(content_id, ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }));
        let mut track = Track { id: 1, ..Track::default() };
        track.clips.push(Clip { id: 1, start_beat: 0.0, length_beats: len, content_id, ..Clip::default() });
        track.next_clip_id = 2;
        song.tracks.push(track);
        if let Some((from, to)) = self.tempo {
            add_tempo_ramp(&mut song, from, to, len);
        }
        song
    }
}

/// SongTempo の直線 `from → to` (拍 0 から `len` まで)。
fn add_tempo_ramp(song: &mut Song, from: f64, to: f64, len: f64) {
    use common::model::{
        AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget,
    };
    let points = vec![
        AutomationPoint { id: 1, time_beat: 0.0, value: from, curve: AutomationCurve::Linear },
        AutomationPoint { id: 2, time_beat: len, value: to, curve: AutomationCurve::Linear },
    ];
    let content_id = song.alloc_content_id();
    song.clip_contents
        .insert(content_id, ClipContent::Automation(AutomationContent { points, next_point_id: 3 }));
    let mut lane = AutomationLane::new(AutomationTarget::SongTempo, f64::from(BPM));
    lane.id = song.alloc_song_lane_id();
    lane.clips.push(AutomationClip {
        id: 1,
        name: "Tempo".into(),
        start_beat: 0.0,
        length_beats: len,
        content_id,
        content_offset_beats: 0.0,
        color: None,
    });
    lane.next_clip_id = 2;
    song.song_lanes.push(lane);
}

/// 1 トラックぶんの描画の器 (live の `TrackScratch` と同じく、エンジン pool と累積器はトラックごと)。
struct TrackState {
    engines: Vec<StretchEngine>,
    accum: Vec<TapeCursor>,
    render_seq: u64,
}

/// 曲を鳴らす器。engine と同じく、刻みごとに現在の BPM で拍を進める。
pub(super) struct Player {
    renderer: AudioClipRenderer,
    tracks: Vec<TrackState>,
    pub(super) playhead: f64,
    sample: u64,
    /// 鳴るテンポを、曲のカーブの何倍にするか (テンポ宛の変調)。
    pub(super) speed: f32,
}

fn compile(song: &Song, source: &Arc<AudioSourceBuffer>) -> AudioClipRenderer {
    let mut cached = HashMap::new();
    cached.insert(1u32, Arc::clone(source));
    let prev = AudioClipRenderer::new(Vec::new(), cached);
    let renderer = compile_audio_schedule(song, Some(&prev), &RecordingSources::default(), None, ENGINE_SR, false);
    assert!(renderer.sources.contains_key(&1), "素材は decode せずに引き継ぐ");
    renderer
}

impl Player {
    pub(super) fn new(song: &Song, source: &Arc<AudioSourceBuffer>) -> Self {
        let renderer = compile(song, source);
        let tracks = (0..song.tracks.len())
            .map(|t| TrackState {
                engines: (0..renderer.engines_per_track.get(t).copied().unwrap_or(0))
                    .map(|_| StretchEngine::new(ENGINE_SR).expect("stretch engine"))
                    .collect(),
                accum: vec![TapeCursor::IDLE; MAX_TAPE_STREAMS_PER_TRACK],
                render_seq: 0,
            })
            .collect();
        Self { renderer, tracks, playhead: 0.0, sample: 0, speed: 1.0 }
    }

    /// 曲を編集して、拍 `beat` (sample `sample`) へ移る。
    pub(super) fn edit_and_seek(&mut self, song: &Song, source: &Arc<AudioSourceBuffer>, beat: f64, sample: u64) {
        self.renderer = compile(song, source);
        (self.playhead, self.sample) = (beat, sample);
    }

    /// 鳴らしたまま曲を編集する。
    pub(super) fn edit(&mut self, song: &Song, source: &Arc<AudioSourceBuffer>) {
        self.renderer = compile(song, source);
    }

    /// いまの所から `block` frame の、拍とサンプルの対応。
    pub(super) fn tempo(&self, song: &Song, block: usize) -> BufferTempo {
        let curve = common::automation::SongTempoCurve::of(song);
        let tick = u64::from(common::mod_graph::MOD_TICK_FRAMES);
        let (mut beat, mut bpms) = (self.playhead, Vec::new());
        for _ in 0..=block as u64 / tick + 1 {
            let bpm = curve.at(beat) * self.speed;
            bpms.push(f64::from(bpm));
            beat += tick as f64 * f64::from(bpm) / (60.0 * f64::from(ENGINE_SR));
        }
        let first = self.sample / tick;
        BufferTempo::of_ticks(curve.at(self.playhead) * self.speed, self.sample, block as u32, ENGINE_SR, |at| bpms.get((at / tick - first) as usize).copied())
    }

    /// 全トラックを `block` frame 鳴らして足した L / R (交互)。
    pub(super) fn next(&mut self, song: &Song, block: usize, transpose: i32, row: Option<crate::launcher::RowTimeSource>) -> Vec<f32> {
        let tempo = self.tempo(song, block);
        let (mut l, mut r) = (vec![0.0f32; block], vec![0.0f32; block]);
        let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
        for (track_idx, state) in self.tracks.iter_mut().enumerate() {
            crate::launcher::render::render_row_audio(
                &self.renderer,
                track_idx,
                row.unwrap_or_default(),
                &mut l,
                &mut r,
                self.playhead,
                tempo,
                ENGINE_SR,
                block as u32,
                transpose,
                &mut ClipRenderState {
                    repitch_accum: &mut state.accum,
                    engines: &mut state.engines,
                    event_l: &mut event_l,
                    event_r: &mut event_r,
                    render_seq: &mut state.render_seq,
                    after_instrument: None,
                },
            );
        }
        self.playhead += tempo.beats(block as f64, ENGINE_SR);
        self.sample += block as u64;
        l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect()
    }
}

/// 曲の全トラックを `beats` 拍ぶん `block` frame ずつ鳴らして足した L / R。
pub(super) fn render(song: &Song, source: &Arc<AudioSourceBuffer>, beats: f64, block: usize, transpose: i32) -> Vec<f32> {
    let mut player = Player::new(song, source);
    let mut out = Vec::new();
    while player.playhead < beats {
        out.extend(player.next(song, block, transpose, None));
    }
    out
}

/// 最大の差と、差のエネルギー / 信号のエネルギー (buffer 長の違う対照は、両方が鳴らした長さまで比べる)。
fn difference(a: &[f32], b: &[f32]) -> (f32, f64) {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let max = a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
    let err: f64 = a.iter().zip(b).map(|(x, y)| f64::from(x - y).powi(2)).sum();
    let sig: f64 = a.iter().map(|x| f64::from(*x).powi(2)).sum();
    assert!(sig > 1.0, "鳴っていない: {sig}");
    (max, err / sig)
}

/// [`Scene::song`] が置く唯一のクリップ。
pub(super) const CLIP: ClipKey = ClipKey { track_id: 1, clip_id: 1 };

/// 分割の入れ方。
#[derive(Clone, Copy, Debug)]
enum Split {
    /// 1 つの clip の中で content を切る (オーディオエディタの `E` / `Shift+E`、時間の削除)。
    Content,
    /// クリップごと割る (片は別の clip の窓)。
    Clips,
}

/// `cuts` のうち長さ `len` の event の内側に入るものだけで割る。
fn split(song: &mut Song, how: Split, cuts: &[f64], len: f64) {
    let cuts: Vec<f64> = cuts.iter().copied().filter(|&c| c > 0.0 && c < len).collect();
    match how {
        Split::Content => {
            let content_id = song.tracks[0].clips[0].content_id;
            song.cut_clip_contents(&[(CLIP, cuts.clone())]);
            assert_eq!(song.tracks[0].clips[0].content_id, content_id, "共有していない content は fork しない");
            let ClipContent::Audio(audio) = &song.clip_contents[&content_id] else { panic!("audio") };
            assert_eq!(audio.events.len(), cuts.len() + 1, "切り口ごとに片ができる");
        }
        Split::Clips => {
            assert_eq!(song.split_clip(CLIP, &cuts).len(), cuts.len() + 1, "切り口ごとに clip が割れる");
        }
    }
}

/// tape / slice 経路: 分割前後の出力が 1 sample も違わない (module doc)。
fn assert_tape_fidelity(label: &str, scene: &Scene, cuts: &[f64], how: Split) {
    let song = scene.song();
    let beats = scene.event.event_length_beats + 0.5;
    let whole = render(&song, &scene.source, beats, 512, scene.transpose);
    let mut pieces = song.clone();
    split(&mut pieces, how, cuts, scene.event.event_length_beats);
    let split_out = render(&pieces, &scene.source, beats, 512, scene.transpose);
    let (max, _) = difference(&whole, &split_out);
    assert!(max == 0.0, "{label} ({how:?}): 分割前後で最大 {max:.3e} 違う");
}

/// スペクトル経路: 分割の差が「同じ event を別の buffer 長で鳴らした差」の桁に収まる (module doc)。
fn assert_spectral_fidelity(label: &str, scene: &Scene, cuts: &[f64], how: Split) {
    let song = scene.song();
    let beats = scene.event.event_length_beats + 0.5;
    let whole = render(&song, &scene.source, beats, 512, scene.transpose);
    let control = render(&song, &scene.source, beats, 480, scene.transpose);
    let (_, partition) = difference(&whole, &control);
    let mut pieces = song.clone();
    split(&mut pieces, how, cuts, scene.event.event_length_beats);
    let split_out = render(&pieces, &scene.source, beats, 512, scene.transpose);
    let (max, rel) = difference(&whole, &split_out);
    assert!(
        rel <= partition * 4.0 + 1e-9,
        "{label} ({how:?}): 分割の差 {rel:.3e} (最大 {max:.3e}) が buffer 長の差 {partition:.3e} を大きく超える \
         = 切り口でストリームが途切れている"
    );
}

/// 48 kHz で 2 秒 (= 120 BPM で 4 拍) の素材を `len` 拍に置いた event。
fn event(mode: StretchMode, len: f64) -> AudioEvent {
    AudioEvent { source_end_frames: 96_000, event_length_beats: len, stretch_mode: mode, ..AudioEvent::default() }
}

/// グリッド線 (0.75 拍ごと) と、グリッドに乗らない位置の両方で切る。
const CUTS: [f64; 4] = [0.75, 1.5, 2.3125, 3.0];

#[test]
fn raw_と_repitch_は分割前と同じ音を読む() {
    let src = source(48_000, 96_000);
    for how in [Split::Content, Split::Clips] {
        assert_tape_fidelity("raw", &Scene::new(event(StretchMode::Raw, 4.0), Arc::clone(&src)), &CUTS, how);
        let raw_pitched = AudioEvent { pitch_semitones: 3.0, ..event(StretchMode::Raw, 4.0) };
        assert_tape_fidelity("raw +3", &Scene::new(raw_pitched, Arc::clone(&src)), &CUTS, how);
        // 伸ばした Repitch (4 拍の素材を 5 拍に) を下げて移調、逆再生も。
        let repitch = AudioEvent { pitch_semitones: -2.0, ..event(StretchMode::Repitch, 5.0) };
        assert_tape_fidelity("repitch stretched -2", &Scene::new(repitch.clone(), Arc::clone(&src)), &CUTS, how);
        let reversed = AudioEvent { reversed: true, ..repitch };
        assert_tape_fidelity("repitch reversed", &Scene::new(reversed, Arc::clone(&src)), &CUTS, how);
    }
    // source SR ≠ engine SR (読み位置が毎 sample 小数になる)。
    let src44 = source(44_100, 88_200);
    let raw44 = AudioEvent { source_end_frames: 88_200, ..event(StretchMode::Raw, 4.0) };
    assert_tape_fidelity("raw 44.1k", &Scene::new(raw44, src44), &CUTS, Split::Content);
}

#[test]
fn slice_は切り口を跨ぐ_slice_もそのまま鳴らす() {
    let src = source(48_000, 96_000);
    let onsets = vec![0, 15_000, 33_000, 51_000, 70_000];
    for how in [Split::Content, Split::Clips] {
        // 伸ばす (gap) / 詰める (cut) / 移調 — どれも slice の途中を切る位置がある。
        for (len, semis) in [(6.0, 0.0), (3.0, 0.0), (4.0, 5.0)] {
            let ev = AudioEvent { onsets: onsets.clone(), pitch_semitones: semis, ..event(StretchMode::Slice, len) };
            assert_tape_fidelity(&format!("slice len {len} pitch {semis}"), &Scene::new(ev, Arc::clone(&src)), &CUTS, how);
        }
    }
}

#[test]
fn テンポが変化していても分割前と同じ音を読む() {
    let src = source(48_000, 96_000);
    for how in [Split::Content, Split::Clips] {
        // native rate の Raw と slice 本体は拍あたりの読み量がテンポで変わる (= take の頭からの拍で決まる)。
        let raw = Scene { tempo: Some((90.0, 150.0)), ..Scene::new(event(StretchMode::Raw, 4.0), Arc::clone(&src)) };
        assert_tape_fidelity("raw tempo ramp", &raw, &CUTS, how);
        let slice = AudioEvent { onsets: vec![0, 20_000, 45_000, 71_000], ..event(StretchMode::Slice, 5.0) };
        let slice = Scene { tempo: Some((140.0, 80.0)), ..Scene::new(slice, Arc::clone(&src)) };
        assert_tape_fidelity("slice tempo ramp", &slice, &CUTS, how);
    }
    // テンポ変化中の Repitch は読み位置を積分するので、細かく割って (1/64 拍 = 1 buffer に何片も、トラックに
    // 数百の event) も片が積分を引き継ぐ。
    let repitch = AudioEvent { pitch_semitones: 2.0, ..event(StretchMode::Repitch, 5.0) };
    let repitch = Scene { tempo: Some((100.0, 160.0)), ..Scene::new(repitch, Arc::clone(&src)) };
    let fine: Vec<f64> = (1..320).map(|i| f64::from(i) / 64.0).collect();
    assert_tape_fidelity("repitch tempo ramp 320 pieces", &repitch, &fine, Split::Content);
}

#[test]
fn 切り口を跨ぐ_fade_のランプは片に続く() {
    let src = source(48_000, 96_000);
    let ev = AudioEvent {
        fade_in_beats: 1.9,
        fade_in_curve: FadeCurve::SCurve,
        fade_out_beats: 2.2,
        fade_out_curve: FadeCurve::Exponential,
        ..event(StretchMode::Raw, 4.0)
    };
    for how in [Split::Content, Split::Clips] {
        // 0.75 / 1.5 は fade-in の途中、2.3125 / 3.0 は fade-out の途中。
        assert_tape_fidelity("fades", &Scene::new(ev.clone(), Arc::clone(&src)), &CUTS, how);
    }
}

#[test]
fn stretch_と_warp_はストリームを引き継いで分割前と同じ音になる() {
    let src = source(48_000, 96_000);
    for how in [Split::Content, Split::Clips] {
        let uniform = AudioEvent { pitch_semitones: 4.0, ..event(StretchMode::Stretch, 5.5) };
        assert_spectral_fidelity("stretch uniform", &Scene::new(uniform, Arc::clone(&src)), &CUTS, how);
        let warped = AudioEvent {
            beat_markers: vec![
                BeatMarker { source_frame: 0, locked_beat: 0.0 },
                BeatMarker { source_frame: 30_000, locked_beat: 1.8 },
                BeatMarker { source_frame: 60_000, locked_beat: 2.6 },
                BeatMarker { source_frame: 96_000, locked_beat: 4.0 },
            ],
            ..event(StretchMode::Stretch, 4.0)
        };
        assert_spectral_fidelity("stretch warp", &Scene::new(warped, Arc::clone(&src)), &CUTS, how);
    }
}

#[test]
fn warp_marker_のある_repitch_と_slice_も分割前と同じ音を読む() {
    let src = source(48_000, 96_000);
    let marker = |source_frame, locked_beat| BeatMarker { source_frame, locked_beat };
    let markers = vec![marker(0, 0.0), marker(30_000, 1.8), marker(60_000, 2.6), marker(96_000, 4.0)];
    let repitch = AudioEvent { beat_markers: markers.clone(), pitch_semitones: -2.0, ..event(StretchMode::Repitch, 4.0) };
    let slice = AudioEvent { beat_markers: markers, onsets: vec![0, 20_000, 45_000, 71_000], ..event(StretchMode::Slice, 4.0) };
    for how in [Split::Content, Split::Clips] {
        for (label, ev) in [("repitch warp", &repitch), ("slice warp", &slice)] {
            assert_tape_fidelity(label, &Scene::new(ev.clone(), Arc::clone(&src)), &CUTS, how);
            let ramp = Scene { tempo: Some((90.0, 150.0)), ..Scene::new(ev.clone(), Arc::clone(&src)) };
            assert_tape_fidelity(label, &ramp, &CUTS, how);
            // エンジンを通す間 (フォルマント) は、先読みの読み方も続きになる。
            let formant = AudioEvent { formant_semitones: 3.0, ..ev.clone() };
            assert_spectral_fidelity(label, &Scene::new(formant, Arc::clone(&src)), &CUTS, how);
        }
    }
}

/// テンポ宛の変調で、鳴るテンポが表と違っても、エンジンを通す Repitch は、一様な marker があっても無くても同じ音を読む (先読みの位置が
/// buffer ごとに跳ばない)。
#[test]
fn 変調したテンポで鳴らしても_marker_のある_repitch_は跳ばない() {
    let src = source(48_000, 96_000);
    let plain = AudioEvent { formant_semitones: 3.0, ..event(StretchMode::Repitch, 4.0) };
    let marker = |source_frame, locked_beat| BeatMarker { source_frame, locked_beat };
    let marked = AudioEvent { beat_markers: vec![marker(0, 0.0), marker(96_000, 4.0)], ..plain.clone() };
    let [plain, marked] = [plain, marked].map(|ev| {
        let mut song = Scene::new(ev, Arc::clone(&src)).song();
        song.song_mod_routings.push(common::model::ModRouting {
            id: 1,
            target: common::model::AutomationTarget::SongTempo,
            source_id: 1,
            depth: 0.1,
            polarity: common::model::Polarity::Unipolar,
            enabled: true,
        });
        let mut player = Player::new(&song, &src);
        player.speed = 1.1;
        let mut out = Vec::new();
        while player.playhead < 4.0 {
            out.extend(player.next(&song, 512, 0, None));
        }
        out
    });
    let (max, rel) = difference(&plain, &marked);
    assert!(rel < 1e-3, "最大 {max:.3e} エネルギー比 {rel:.3e}");
}

/// 測定器の対照: 同じ分割でも後ろの片を **別のトラック** (= 別のエンジン pool で、ストリームを引き継げない)
/// に置くと、切り口で prime し直した差が出て、スペクトル経路の許容を大きく超える。 上のテストが
/// 「引き継ぎが切れたら落ちる」ことの確認。
#[test]
fn 対照_ストリームを引き継げないと切り口で許容を超える差が出る() {
    let src = source(48_000, 96_000);
    let scenes = [
        ("stretch uniform", Scene::new(AudioEvent { pitch_semitones: 4.0, ..event(StretchMode::Stretch, 5.5) }, Arc::clone(&src))),
        ("raw formant", Scene::new(AudioEvent { formant_semitones: 3.0, ..event(StretchMode::Raw, 4.0) }, Arc::clone(&src))),
    ];
    for (label, scene) in scenes {
        let song = scene.song();
        let beats = scene.event.event_length_beats + 0.5;
        let whole = render(&song, &src, beats, 512, 0);
        let (_, partition) = difference(&whole, &render(&song, &src, beats, 480, 0));
        let mut pieces = song.clone();
        split(&mut pieces, Split::Clips, &[2.0], scene.event.event_length_beats);
        let moved = pieces.tracks[0].clips.split_off(1);
        pieces.tracks.push(Track { id: 2, clips: moved, next_clip_id: 10, ..Track::default() });
        let (_, rel) = difference(&whole, &render(&pieces, &src, beats, 512, 0));
        assert!(
            rel > partition * 4.0 + 1e-9,
            "{label}: 引き継げない片の差 {rel:.3e} が許容 (buffer 長の差 {partition:.3e} の 4 倍) に収まってしまう"
        );
    }
}

/// Auto-Crossfade (`Song::crossfade_adjacent`) は **窓の端の片の take の続き** を境界の向こうへ鳴らし合う。
///
/// 同じ素材の続きを同じ位置で重ねるので、境界の両側が分割の片 (content を共有する 2 クリップ) でも、
/// 連続した素材を 2 つの content に置いた隣り合うクリップ (event の端に隠れた素材が無い) でも、
/// クロスフェードした出力は切れ目の無い 1 つの event と同じ音になる。 張り出しの区間で隣の片をもう一度
/// 鳴らすと (二重) 差は素材の振幅の桁、素材の続きを鳴らさずにランプだけ掛けると (落ち込み) 差は
/// ランプの深さの桁になる。 残る差はランプ 1 本ぶんの sample の丸め (fade-out が最後の sample で 0 に
/// 届く定義、`FadeRamps::gain`) だけ。
#[test]
fn クロスフェードは隣の片を二度鳴らさず音量も落ち込まない() {
    let src = source(48_000, 96_000);
    let whole = Scene::new(event(StretchMode::Raw, 4.0), Arc::clone(&src)).song();
    let reference = render(&whole, &src, 4.5, 512, 0);
    // 0.25 拍 = 6,000 sample のランプ。 丸めの差は振幅 (< 0.6) / 6,000 の桁。
    let tolerance = 2e-4;
    let keys = [ClipKey { track_id: 1, clip_id: 1 }, ClipKey { track_id: 1, clip_id: 2 }];

    // 分割の片: 2 クリップが同じ content の [0, 2) と [2, 4) を見る。
    let mut split_pair = whole.clone();
    split_pair.split_clip(CLIP, &[2.0]);
    let shared = split_pair.tracks[0].clips.iter().map(|c| c.content_id).collect::<Vec<_>>();
    assert_eq!(shared[0], shared[1], "前提: 分割の片は content を共有する");
    assert!(split_pair.crossfade_adjacent(keys[0], keys[1], 0.25).applied, "境界にクロスフェードが掛かる");
    let clips = &split_pair.tracks[0].clips;
    assert_eq!((clips[0].xfade_tail_beats, clips[1].xfade_lead_beats), (0.125, 0.125), "両側に半分ずつ張り出す");
    let (max, _) = difference(&reference, &render(&split_pair, &src, 4.5, 512, 0));
    assert!(max < tolerance, "分割の片のクロスフェードが分割前と最大 {max:.3e} 違う (隣の片を二度鳴らす / 境界で落ち込む)");
    // 中身ごと伸ばすと、ランプも張り出しごと伸びる。
    split_pair.stretch_clip(keys[1], |c| c.length_beats = 3.0);
    let stretched = &split_pair.tracks[0].clips[1];
    let (_, fade) = stretched.fades(&split_pair.clip_contents[&stretched.content_id])[0];
    assert_eq!((fade.fade_in_lead_beats, fade.fade_in_beats), (0.1875, 0.375));

    // 連続した素材を別々の content に置いた 2 クリップ: event の端の外に隠れた素材は無いが、source には続きがある。
    let mut adjacent = whole.clone();
    let halves = [(0.0, 0, 48_000), (2.0, 48_000, 96_000)];
    adjacent.tracks[0].clips.clear();
    for (i, (start, from, to)) in halves.into_iter().enumerate() {
        let ev = AudioEvent { id: 1, source_id: 1, source_start_frames: from, source_end_frames: to, ..event(StretchMode::Raw, 2.0) };
        let content_id = adjacent.alloc_content_id();
        adjacent.clip_contents.insert(content_id, ClipContent::Audio(AudioContent { events: vec![ev], next_event_id: 2 }));
        adjacent.tracks[0].clips.push(Clip { id: keys[i].clip_id, start_beat: start, length_beats: 2.0, content_id, ..Clip::default() });
    }
    adjacent.tracks[0].next_clip_id = 3;
    let (butt, _) = difference(&reference, &render(&adjacent, &src, 4.5, 512, 0));
    assert!(butt == 0.0, "前提: 突き合わせただけなら 1 つの event と同じ音 (最大 {butt:.3e})");
    assert!(adjacent.crossfade_adjacent(keys[0], keys[1], 0.25).applied);
    let (max, _) = difference(&reference, &render(&adjacent, &src, 4.5, 512, 0));
    assert!(max < tolerance, "隣り合う content のクロスフェードで最大 {max:.3e} 違う (境界で音量が落ち込んでいる)");
}

/// 値が 1 のままの素材。 出力がそのままゲインになる。
fn constant_source() -> Arc<AudioSourceBuffer> {
    Arc::new(AudioSourceBuffer::decoded(ORIGIN.into(), ENGINE_SR, vec![vec![1.0; 96_000]; 2]))
}

/// アレンジに描く fade の線 (`Clip::fades`) の、曲の拍 `beat` での高さ。 クリップの無い所は 0。
fn drawn_gain(song: &Song, beat: f64) -> f32 {
    let shown = |c: &&Clip| (c.start_beat..c.start_beat + c.length_beats).contains(&beat);
    let heights = song.tracks[0].clips.iter().filter(shown).flat_map(|c| {
        let local = beat - c.content_origin_beat();
        c.fades(&song.clip_contents[&c.content_id]).into_iter().map(move |(_, fade)| {
            let (start, end) = fade.span();
            if (start..end).contains(&local) { fade.gain_at(local - start) } else { 0.0 }
        })
    });
    heights.sum()
}

/// 値 1 の素材 ([`constant_source`]) で鳴らした L = ゲイン。
fn heard_gain(song: &Song, beats: f64) -> Vec<f32> {
    render(song, &constant_source(), beats, 512, 0).into_iter().step_by(2).collect()
}

/// 鳴る音のゲインが、描いた線 ([`drawn_gain`]) と一致する。
fn assert_heard_as_drawn(what: &str, song: &Song, beats: f64) -> Vec<f32> {
    let heard = heard_gain(song, beats);
    // クリップの端は 0.25 拍 (6,000 sample) の倍数にあるので、その前後は踏まない。
    for i in (50..heard.len()).step_by(100) {
        let beat = i as f64 / BEAT_FRAMES;
        let drawn = drawn_gain(song, beat);
        assert!((heard[i] - drawn).abs() < 1e-3, "{what}: 拍 {beat:.3} の音は {} で、線は {drawn}", heard[i]);
    }
    heard
}

/// 1 拍の sample 数 ([`BPM`] / [`ENGINE_SR`])。
const BEAT_FRAMES: f64 = 24_000.0;

fn trim_tail(song: &mut Song, key: ClipKey, length: f64) {
    song.trim_clip(key, |c| c.length_beats = length);
}

fn trim_head(song: &mut Song, key: ClipKey, by: f64) {
    song.trim_clip(key, |c| {
        c.start_beat += by;
        c.content_offset_beats += by;
        c.length_beats -= by;
    });
}

/// [`CLIP`] の後ろに続くクリップ。
const NEXT: ClipKey = ClipKey { track_id: 1, clip_id: 2 };

/// [`CLIP`] を Raw にしてテンポを上げ、伸びた分を [`NEXT`] の頭で止める。
fn stop_prev(song: &mut Song) {
    let Some(ClipContent::Audio(audio)) = song.clip_contents.get_mut(&song.tracks[0].clips[0].content_id) else { panic!("audio") };
    audio.events.iter_mut().for_each(|e| e.stretch_mode = StretchMode::Raw);
    song.rescale_raw_clips_for_bpm(120.0, 150.0);
    let prev = &song.tracks[0].clips[0];
    assert_eq!((prev.length_beats, prev.tempo_hidden_beats()), (2.0, 0.5));
    let loudest = heard_gain(song, 4.5).into_iter().fold(0.0, f32::max);
    assert!(loudest < 1.0 + 1e-3, "止まっている間に二重に鳴る: {loudest}");
}

type Edit = (&'static str, fn(&mut Song));

/// クロスフェードの張り出しは、境界に向かい合うランプが揃っている間だけ鳴る: 端を動かしたり隣を差し替えたりした後は
/// 描いた線のとおりに鳴り (張り出しだけが残ると隣と二重に鳴る)、元へ戻せばクロスフェードも戻る。
#[test]
fn クロスフェードの張り出しは相手のランプがある間だけ鳴る() {
    let mut song = Scene::new(event(StretchMode::Repitch, 4.0), constant_source()).song();
    song.split_clip(CLIP, &[2.0]);
    assert!(song.crossfade_adjacent(CLIP, NEXT, 0.25).applied, "前提: 掛かる");
    /// 後ろを消し、fade の無い別のクリップを `start` に置く。
    fn replace_next(s: &mut Song, start: f64) {
        s.tracks[0].clips.retain(|c| c.id == CLIP.clip_id);
        let plain = AudioContent { events: vec![AudioEvent { id: 1, source_id: 1, ..event(StretchMode::Repitch, 4.0) }], next_event_id: 2 };
        let content_id = s.alloc_content(ClipContent::Audio(plain), String::new());
        let clip = Clip { id: 3, start_beat: start, length_beats: 1.0, content_id, content_offset_beats: start, ..Clip::default() };
        s.tracks[0].clips.push(clip);
    }
    let broken: [Edit; 6] = [
        ("後ろの左端を縮めて、前を伸ばす", |s| {
            trim_head(s, NEXT, 0.5);
            trim_tail(s, CLIP, 2.5);
        }),
        ("前の右端を縮めて、後ろを伸ばす", |s| {
            trim_tail(s, CLIP, 1.5);
            trim_head(s, NEXT, -0.5);
        }),
        ("前を中身ごと伸ばす", |s| {
            s.stretch_clip(CLIP, |c| c.length_beats = 2.5);
        }),
        ("後ろを別のクリップに替える", |s| replace_next(s, 2.0)),
        ("エディタの編集で前を伸ばして別のクリップに接する", |s| {
            replace_next(s, 3.0);
            s.extend_clip_to(CLIP, 3.0);
        }),
        ("前の fade を消す", |s| {
            s.set_clip_fade(CLIP, 0, |f| f.with_beats(FadeEdge::Out, 0.0));
        }),
    ];
    for (what, edit) in broken {
        let mut edited = song.clone();
        edit(&mut edited);
        let clips = &edited.tracks[0].clips;
        assert_eq!(clips[0].song_window().1, clips[1].start_beat, "{what}: 前提: 接している");
        assert_heard_as_drawn(what, &edited, 4.5);
    }
    let restored: [Edit; 2] = [
        ("後ろの左端を縮めて戻す", |s| {
            trim_head(s, NEXT, 0.5);
            trim_head(s, NEXT, -0.5);
        }),
        ("前の右端を縮めて戻す", |s| {
            trim_tail(s, CLIP, 1.5);
            trim_tail(s, CLIP, 2.0);
        }),
    ];
    let crossfaded = heard_gain(&song, 4.5);
    for (what, edit) in restored {
        let mut edited = song.clone();
        edit(&mut edited);
        let (max, _) = difference(&heard_gain(&edited, 4.5), &crossfaded);
        assert!(max < 1e-3, "{what}: 最大 {max:.3e} 違う");
    }
}

/// 境界の片側にしか素材の続きが無いクロスフェード (前がファイルの末尾で終わる / 後ろがファイルの頭から始まる) は、
/// 続きのある側だけが張り出す。境界に触らない編集をしても、境界で音は途切れない。
#[test]
fn 素材が片側にしか無いクロスフェードも境界で途切れない() {
    let half = |frames: (u64, u64)| AudioEvent {
        source_start_frames: frames.0,
        source_end_frames: frames.1,
        ..event(StretchMode::Repitch, 2.0)
    };
    // 前と後ろの event。`true` = 前に続きがあり、後ろはファイルの頭から。
    let pair = |tail_only: bool| {
        let (prev, next) = if tail_only { ((0, 48_000), (0, 48_000)) } else { ((48_000, 96_000), (48_000, 96_000)) };
        let mut song = Scene::new(half(prev), constant_source()).song();
        let content = AudioContent { events: vec![AudioEvent { id: 1, source_id: 1, ..half(next) }], next_event_id: 2 };
        let content_id = song.alloc_content(ClipContent::Audio(content), String::new());
        song.tracks[0].clips.push(Clip { id: 2, start_beat: 2.0, length_beats: 2.0, content_id, ..Clip::default() });
        song.tracks[0].next_clip_id = 3;
        song
    };
    // (いつ, 何をするか): クロスフェードを掛ける前か後か。
    let edits: [(bool, Edit); 12] = [
        (false, ("掛けただけ", |_| {})),
        (true, ("境界の片をエディタで割ってから掛ける", |s| {
            s.cut_clip_contents(&[(CLIP, vec![1.5]), (NEXT, vec![0.5])]);
        })),
        (false, ("前を中身ごと縮める", |s| {
            s.stretch_clip(CLIP, |c| {
                c.start_beat = 0.5;
                c.length_beats = 1.5;
            });
        })),
        (false, ("後ろを中身ごと縮める", |s| {
            s.stretch_clip(NEXT, |c| c.length_beats = 1.5);
        })),
        (false, ("前の頭に fade を付ける", |s| {
            s.set_clip_fade(CLIP, 0, |f| f.with_beats(FadeEdge::In, 0.5));
        })),
        (false, ("後ろの尻に fade を付ける", |s| {
            s.set_clip_fade(NEXT, 0, |f| f.with_beats(FadeEdge::Out, 0.5));
        })),
        (false, ("前を割る", |s| {
            assert_eq!(s.split_clip(CLIP, &[1.5]).len(), 2);
        })),
        (false, ("後ろを割る", |s| {
            assert_eq!(s.split_clip(NEXT, &[2.5]).len(), 2);
        })),
        (false, ("クリップの並びが拍の順でない", |s| s.tracks[0].clips.reverse())),
        (false, ("後ろだけがテンポに合わせて縮む", |s| {
            let next = s.tracks[0].clips[1].content_id;
            let Some(ClipContent::Audio(audio)) = s.clip_contents.get_mut(&next) else { panic!("audio") };
            audio.events[0].stretch_mode = StretchMode::Raw;
            s.rescale_raw_clips_for_bpm(120.0, 90.0);
            assert_eq!(s.tracks[0].clips[1].length_beats, 1.5);
        })),
        (false, ("止まった前が、テンポを戻して元に戻る", |s| {
            stop_prev(s);
            s.rescale_raw_clips_for_bpm(150.0, 120.0);
        })),
        (false, ("後ろの右端にも続けて掛ける", |s| {
            let third = Clip { id: 3, start_beat: 3.5, length_beats: 0.5, ..s.tracks[0].clips[1].clone() };
            s.trim_clip(NEXT, |c| c.length_beats = 1.5);
            s.tracks[0].clips.push(third);
            let third = ClipKey { track_id: 1, clip_id: 3 };
            s.unshare_clip(third);
            assert!(s.crossfade_adjacent(NEXT, third, 0.25).applied);
        })),
    ];
    for tail_only in [true, false] {
        for (before, (what, edit)) in edits {
            let mut song = pair(tail_only);
            if before {
                edit(&mut song);
            }
            assert!(song.crossfade_adjacent(CLIP, NEXT, 0.25).applied, "{what}: 掛かる");
            let clips = &song.tracks[0].clips;
            let overhang = if tail_only { (0.125, 0.0) } else { (0.0, 0.125) };
            assert_eq!((clips[0].xfade_tail_beats, clips[1].xfade_lead_beats), overhang, "前提: 片側だけ張り出す");
            if !before {
                edit(&mut song);
            }
            // 境界は拍 2。0.125 拍 (3,000 sample) のランプの 1 sample の差は 1e-3 より小さい。
            let heard = heard_gain(&song, 4.5);
            for i in (1.0 * BEAT_FRAMES) as usize + 100..(3.0 * BEAT_FRAMES) as usize {
                let step = (heard[i] - heard[i - 1]).abs();
                assert!(step < 1e-3, "{what} (前だけ {tail_only}): 拍 {:.4} で {step} 跳ぶ", i as f64 / BEAT_FRAMES);
            }
        }
    }
}

/// クロスフェードで境界の先へ鳴るのは、ランプを持つ片だけ。境界に重なっている別の片は、クリップの端で止まる。
#[test]
fn 境界に重なる別の片はクロスフェードに乗って漏れない() {
    let mut song = Scene::new(event(StretchMode::Repitch, 4.0), constant_source()).song();
    song.split_clip(CLIP, &[2.0]);
    song.unshare_clip(CLIP);
    song.unshare_clip(NEXT);
    let prev = song.tracks[0].clips[0].content_id;
    let Some(ClipContent::Audio(audio)) = song.clip_contents.get_mut(&prev) else { panic!("audio") };
    let below = audio.events[0].clone();
    audio.adopt_events(vec![below]);
    assert!(song.crossfade_adjacent(CLIP, NEXT, 0.25).applied, "前提: 掛かる");
    let heard = heard_gain(&song, 4.5);
    let at = |beat: f64| heard[(beat * BEAT_FRAMES) as usize];
    assert!((at(1.5) - 2.0).abs() < 1e-3, "前提: 前は 2 つ重なって鳴る ({})", at(1.5));
    for beat in [2.01, 2.05, 2.1, 2.5] {
        assert!((at(beat) - 1.0).abs() < 1e-3, "拍 {beat}: {} (重なる片が境界の先へ漏れている)", at(beat));
    }
}

/// 長い fade の途中で割った片が境界に重なっていても、クロスフェードの長さはその fade の残りにはならない。
#[test]
fn 重なる片の長い_fade_の残りはクロスフェードに乗らない() {
    let mut song = Scene::new(event(StretchMode::Repitch, 4.0), constant_source()).song();
    let content_id = song.tracks[0].clips[0].content_id;
    let Some(ClipContent::Audio(audio)) = song.clip_contents.get_mut(&content_id) else { panic!("audio") };
    let faded = AudioEvent { fade_in_beats: 3.0, fade_out_beats: 3.0, ..audio.events[0].clone() };
    audio.adopt_events(vec![faded]);
    song.split_clip(CLIP, &[2.0]);
    let before = heard_gain(&song, 4.5);
    assert!(song.crossfade_adjacent(CLIP, NEXT, 0.25).applied, "前提: 掛かる");
    let after = heard_gain(&song, 4.5);
    for i in (50..after.len()).step_by(100) {
        let beat = i as f64 / BEAT_FRAMES;
        // ランプは境界の前後 0.125 拍。
        if (beat - 2.0).abs() > 0.13 {
            assert!((after[i] - before[i]).abs() < 1e-3, "拍 {beat:.3}: 掛ける前 {} / 後 {}", before[i], after[i]);
        }
    }
}

/// 描いた線と鳴る音は、クリップの端をどう動かしても、中身をほかのクリップと共有していても一致する。
#[test]
fn 描いた_fade_の線は鳴る音のゲインと一致する() {
    let faded = AudioEvent {
        fade_in_beats: 1.0,
        fade_in_curve: FadeCurve::SCurve,
        fade_out_beats: 1.5,
        fade_out_curve: FadeCurve::Arc { bend: 2.0 },
        ..event(StretchMode::Repitch, 4.0)
    };
    // 拍 0 と拍 5 に、同じ中身の 4 拍のクリップ。
    let mut song = Scene::new(faded, constant_source()).song();
    let linked = Clip { id: 2, start_beat: 5.0, ..song.tracks[0].clips[0].clone() };
    song.tracks[0].clips.push(linked);
    song.tracks[0].next_clip_id = 3;
    let original = heard_gain(&song, 12.0);

    let tail = |song: &mut Song, length: f64| trim_tail(song, CLIP, length);
    let head = |song: &mut Song, by: f64| trim_head(song, CLIP, by);
    let fade_out = |song: &mut Song, beats: f64| {
        song.set_clip_fade(CLIP, 0, |f| f.with_beats(FadeEdge::Out, beats));
    };
    let stretch = |song: &mut Song, length: f64| {
        song.stretch_clip(CLIP, |c| c.length_beats = length);
    };
    let unshare = |song: &mut Song| {
        song.unshare_clip(CLIP);
    };
    type Edit<'a> = (&'a str, Box<dyn Fn(&mut Song) + 'a>);
    let edits: Vec<Edit> = vec![
        ("何もしない", Box::new(|_| {})),
        ("リンクしたまま右端を縮める", Box::new(|s| tail(s, 3.0))),
        ("リンクしたまま左端を縮める", Box::new(|s| head(s, 0.5))),
        ("右端を縮める", Box::new(|s| {
            unshare(s);
            tail(s, 3.0);
        })),
        ("左端を縮める", Box::new(|s| {
            unshare(s);
            head(s, 0.5);
        })),
        ("リンクしたまま縮めて、掛け直す", Box::new(|s| {
            tail(s, 3.0);
            fade_out(s, 0.5);
        })),
        ("縮めて、掛け直す", Box::new(|s| {
            unshare(s);
            tail(s, 3.0);
            fade_out(s, 2.0);
        })),
        ("両端の fade が重なるまで縮める", Box::new(|s| {
            unshare(s);
            fade_out(s, 3.5);
            tail(s, 2.0);
        })),
        ("ほかのクリップで上書きする", Box::new(|s| s.carve_clip_range(1, 2.5, 5.0, None))),
        ("上書きされてから、掛け直す", Box::new(|s| {
            s.carve_clip_range(1, 2.5, 5.0, None);
            fade_out(s, 1.0);
        })),
        ("割って、後ろの片の頭を縮める", Box::new(|s| {
            s.split_clip(CLIP, &[2.0]);
            let second = s.tracks[0].clips.iter().find(|c| c.start_beat == 2.0).expect("後ろの片").id;
            s.trim_clip(ClipKey { track_id: 1, clip_id: second }, |c| {
                c.start_beat += 0.75;
                c.content_offset_beats += 0.75;
                c.length_beats -= 0.75;
            });
        })),
        ("中身ごと伸ばす", Box::new(|s| stretch(s, 5.0))),
        ("縮めてから、中身ごと縮める", Box::new(|s| {
            tail(s, 3.0);
            stretch(s, 2.0);
        })),
    ];
    for (what, edit) in edits {
        let mut edited = song.clone();
        edit(&mut edited);
        let heard = assert_heard_as_drawn(what, &edited, 12.0);
        let second = 5 * 24_000..;
        assert_eq!(heard[second.clone()], original[second], "{what}: リンクしたもう 1 つのクリップの音が変わった");
    }

    // 時間ごと動かしても同じ。境目は fade の途中・間・クリップの端の外。
    type TimeEdit = fn(&mut Song) -> bool;
    let times: [(&str, TimeEdit); 6] = [
        ("間の時間を消す", |s| s.delete_time_range(1.5, 2.25).is_some()),
        ("fade の途中から消す", |s| s.delete_time_range(3.0, 4.5).is_some()),
        ("fade の途中まで消す", |s| s.delete_time_range(4.5, 5.5).is_some()),
        ("fade の途中に差し込む", |s| s.insert_time(0.5, 1.0).is_some()),
        ("fade の途中から複製する", |s| s.duplicate_time_range(3.0, 5.5).is_some()),
        ("fade の途中で切って貼り戻す", |s| {
            let (copy, _) = s.cut_time_range(0.5, 3.0).expect("カット");
            s.paste_time_range(0.5, &copy).is_some()
        }),
    ];
    for (what, edit) in times {
        for own in [false, true] {
            let mut edited = song.clone();
            if own {
                unshare(&mut edited);
            }
            assert!(edit(&mut edited), "{what}: 動かなかった");
            assert_heard_as_drawn(what, &edited, 12.0);
        }
    }

    // 縮めた端を戻せば、元の音に戻る。
    for own in [false, true] {
        let mut back = song.clone();
        if own {
            unshare(&mut back);
        }
        for (to_tail, to_head) in [(3.0, 0.5), (1.0, 1.25)] {
            tail(&mut back, to_tail);
            head(&mut back, to_head);
            assert_ne!(heard_gain(&back, 12.0), original, "縮んでいる");
            head(&mut back, -to_head);
            tail(&mut back, 4.0);
        }
        let (max, _) = difference(&heard_gain(&back, 12.0), &original);
        assert!(max < 1e-6, "縮めて戻したら最大 {max:.3e} 違う (自分だけの中身: {own})");
    }
}

/// 片のストリームの引き継ぎ (buffer の途中で前の片が鳴り終え、同じエンジンを後ろの片が続ける) と、take の
/// 座標の fade ランプが、audio thread で確保しない (Rust / vendored C++ の両方)。
#[cfg(feature = "rt-assert")]
#[test]
fn 片の引き継ぎと_fade_ランプは_audio_thread_で確保しない() {
    let src = source(48_000, 96_000);
    let faded = |mode| AudioEvent { pitch_semitones: 4.0, formant_semitones: 3.0, fade_in_beats: 2.0, fade_out_beats: 2.0, ..event(mode, 5.5) };
    let marker = |source_frame, locked_beat| BeatMarker { source_frame, locked_beat };
    let beat_markers = vec![marker(0, 0.0), marker(40_000, 3.0), marker(96_000, 5.5)];
    assert_no_alloc_while_split(&src, faded(StretchMode::Stretch));
    assert_no_alloc_while_split(&src, AudioEvent { beat_markers: beat_markers.clone(), ..faded(StretchMode::Repitch) });
    assert_no_alloc_while_split(&src, AudioEvent { beat_markers, onsets: vec![0, 20_000, 45_000, 71_000], ..faded(StretchMode::Slice) });
}

#[cfg(feature = "rt-assert")]
fn assert_no_alloc_while_split(src: &Arc<AudioSourceBuffer>, ev: AudioEvent) {
    let mut song = Scene::new(ev, Arc::clone(src)).song();
    split(&mut song, Split::Clips, &CUTS, 5.5);
    let mut cached = HashMap::new();
    cached.insert(1u32, Arc::clone(src));
    let renderer = compile_audio_schedule(&song, Some(&AudioClipRenderer::new(Vec::new(), cached)), &RecordingSources::default(), None, ENGINE_SR, false);
    assert_eq!(renderer.engines_per_track.first().copied(), Some(1), "片は重ならないのでエンジンは 1 基");
    let mut engines = vec![StretchEngine::new(ENGINE_SR).expect("engine")];
    let mut accum = vec![TapeCursor::IDLE; MAX_TAPE_STREAMS_PER_TRACK];
    let (mut event_l, mut event_r) = (vec![0.0f32; common::process_data::MAX_FRAMES], vec![0.0f32; common::process_data::MAX_FRAMES]);
    let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
    let samples_per_beat = f64::from(ENGINE_SR) * 60.0 / f64::from(BPM);
    let mut render_seq = 0u64;
    // SAFETY: 引数なしのカウンタ読み出し。
    let cxx_before = unsafe { signalsmith_sys::sms_alloc_count() };
    assert_ne!(cxx_before, u64::MAX, "signalsmith-sys/alloc-count が有効になっていない");
    let buffers = (6.0 * samples_per_beat / 512.0) as u64;
    assert_no_alloc::assert_no_alloc(|| {
        for buf in 0..buffers {
            render_audio_events(
                &renderer,
                0,
                RowSource::default(),
                &mut l,
                &mut r,
                (buf * 512) as f64 / samples_per_beat,
                BPM,
                ENGINE_SR,
                512,
                0,
                &mut ClipRenderState {
                    repitch_accum: &mut accum,
                    engines: &mut engines,
                    event_l: &mut event_l,
                    event_r: &mut event_r,
                    render_seq: &mut render_seq,
                    after_instrument: None,
                },
            );
        }
    });
    // SAFETY: 同上。
    let cxx_after = unsafe { signalsmith_sys::sms_alloc_count() };
    assert_eq!(cxx_after, cxx_before, "vendored C++ エンジンが RT で確保した");
    assert_eq!(engines[0].stream_key(), Some(1), "エンジンで描いた buffer がある");
}

#[test]
fn フォルマントとグローバルトランスポーズもストリームを引き継ぐ() {
    let src = source(48_000, 96_000);
    for how in [Split::Content, Split::Clips] {
        let formant = AudioEvent { formant_semitones: 3.0, ..event(StretchMode::Raw, 4.0) };
        assert_spectral_fidelity("raw formant", &Scene::new(formant, Arc::clone(&src)), &CUTS, how);
        let transposed = Scene { transpose: 5, ..Scene::new(event(StretchMode::Repitch, 4.0), Arc::clone(&src)) };
        assert_spectral_fidelity("repitch transpose", &transposed, &CUTS, how);
    }
}

/// テンポが動いている間、読む位置は跳ばない。Raw とスライスの中身は元の速さのまま進み、Repitch の速さは滑らかに変わる。
#[test]
fn テンポが動いても読む位置は跳ばない() {
    let frames = 480_000u64;
    // 値 = 読んでいる位置。
    let plane: Vec<f32> = (0..frames).map(|i| i as f32 / frames as f32).collect();
    let src = Arc::new(AudioSourceBuffer::decoded(std::path::PathBuf::from(ORIGIN), ENGINE_SR, vec![plane]));
    let onsets = vec![0, 100_000, 200_000, 300_000];
    for (mode, onsets, jumps) in [
        (StretchMode::Raw, vec![], 0),
        (StretchMode::Slice, vec![], 0),
        (StretchMode::Slice, onsets, 3),
        (StretchMode::Repitch, vec![], 0),
    ] {
        for tempo in [(60.0, 120.0), (120.0, 125.0), (200.0, 90.0)] {
            let ev = AudioEvent {
                source_end_frames: frames,
                event_length_beats: 8.0,
                stretch_mode: mode,
                onsets: onsets.clone(),
                ..AudioEvent::default()
            };
            let scene = Scene { tempo: Some(tempo), ..Scene::new(ev, src.clone()) };
            let out = render(&scene.song(), &src, 7.9, 512, 0);
            let steps: Vec<f64> = out
                .iter()
                .step_by(2)
                .map(|v| f64::from(*v) * frames as f64)
                .collect::<Vec<_>>()
                .windows(2)
                // スライスの間の無音は、位置を持たない。
                .filter(|w| w[0] > 0.0 && w[1] > 0.0)
                .map(|w| w[1] - w[0])
                .collect();
            assert!(steps.len() > 100_000, "前提: 鳴っている ({mode:?} {tempo:?}: {})", steps.len());
            let jumped = match mode {
                StretchMode::Repitch => steps.windows(2).filter(|w| (w[1] - w[0]).abs() > 0.1).count(),
                _ => steps.iter().filter(|d| (**d - 1.0).abs() > 0.1).count(),
            };
            assert!(jumped <= jumps, "{mode:?} (印 {}) {tempo:?}: {jumped} 回跳んだ", onsets.len());
        }
    }
}
