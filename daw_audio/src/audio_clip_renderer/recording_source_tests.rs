//! 録音しながら鳴らす素材 (`docs/plan_session_cell_recording.md` §4.4)。仮のセルを録音中のメモリから鳴らし、鳴らしたまま
//! 本物のセルに替えた出力を、全部録り終えた素材を始めから本物のセルで鳴らした出力と比べる。

use super::*;
use crate::audio_source::{TakeMemory, TakeMemoryWriter};
use crate::launcher::{RowPhase, RowTimeSource};
use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, ClipKey, SessionClip, Track};

const SR: u32 = 48_000;
const CELL: ClipKey = ClipKey { track_id: 1, clip_id: 7 };
const SOURCE: AudioSourceId = 3;
const BLOCK: usize = 256;
/// 録音の上限 (30 分)。仮のセルの長さ。
const LIMIT: u64 = 30 * 60 * SR as u64;
/// 実際に借りる長さ (`rt-assert` の確保は 0 を全部書くので、上限ぶんは借りない)。
const BORROWED: u64 = 3 * SR as u64;

/// 録った音 (ch, フレーム)。1 フレームずれても値が変わる。
fn recorded(ch: usize, i: usize) -> f32 {
    let t = i as f64 / f64::from(SR);
    let tone = std::f64::consts::TAU * (330.0 + 90.0 * t) * if ch == 0 { 1.0 } else { 1.3 } * t;
    (tone.sin() * (0.7 - 0.2 * t)) as f32
}

/// 1 小節を録ったセル 1 つの曲。`frames` = event の長さ (仮のセルは上限)、`scene_id` = 0 なら仮のセル。録音は `path` にある。
/// 録り始めに曲へ掛かっていた移調 `recorded_at` は、event の音程から引いてある。
fn song(bpm: f32, (transpose, recorded_at): (i8, i8), scene_id: u32, frames: u64, path: &str) -> Song {
    let mut song = Song { bpm, transpose, ..Song::default() };
    let source = AudioSource {
        path: AudioSourcePath::Absolute(path.into()),
        sample_rate: SR,
        channels: 2,
        frames,
        original_bpm: None,
        root_key: None,
    };
    song.media.audio_sources.insert(SOURCE, source);
    let span = song.natural_span(None, SR, 0, frames);
    let event = AudioEvent {
        id: 1,
        source_id: SOURCE,
        source_end_frames: frames,
        event_length_beats: span.length_beats,
        stretch_mode: span.stretch_mode,
        pitch_semitones: -f32::from(recorded_at),
        ..AudioEvent::default()
    };
    let content_id = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new());
    let length_beats = if scene_id == 0 { span.length_beats } else { 4.0 };
    let clip = Clip { id: CELL.clip_id, length_beats, content_id, ..Clip::default() };
    song.tracks = vec![Track { id: CELL.track_id, session_clips: vec![SessionClip { scene_id, clip, launch: Default::default() }], ..Track::default() }];
    song
}

fn compile(song: &Song, prev: &AudioClipRenderer, table: &RecordingSources) -> AudioClipRenderer {
    let out = compile_audio_schedule(song, Some(prev), table, None, SR, false);
    assert!(!has_undecoded_sources(song, &out, table, None), "ファイルから decode しに行く");
    out
}

/// 行 1 本を、4 拍で折り返すセルとして鳴らす器。
struct Row {
    bpm: f32,
    transpose: i32,
    beat: f64,
    engines: Vec<StretchEngine>,
    accum: Vec<TapeCursor>,
    seq: u64,
}

impl Row {
    fn new(bpm: f32, transpose: i8) -> Self {
        Self {
            bpm,
            transpose: i32::from(transpose),
            beat: 0.0,
            engines: (0..4).map(|_| StretchEngine::new(SR).expect("engine")).collect(),
            accum: vec![TapeCursor::IDLE; MAX_TAPE_STREAMS_PER_TRACK],
            seq: 0,
        }
    }

    fn next(&mut self, renderer: &AudioClipRenderer, out: &mut Vec<[f32; 2]>) {
        let cell = RowPhase::Cell { clip_id: CELL.clip_id, launch_beat: 0.0, loop_len: 4.0, cell_start_beat: 0.0, looping: true };
        let row = RowTimeSource { head: cell, tail: cell, switch_frame: BLOCK as u32, ..RowTimeSource::default() };
        let (mut l, mut r) = ([0.0; BLOCK], [0.0; BLOCK]);
        let (mut event_l, mut event_r) = ([0.0; BLOCK], [0.0; BLOCK]);
        let mut state = ClipRenderState {
            repitch_accum: &mut self.accum,
            engines: &mut self.engines,
            event_l: &mut event_l,
            event_r: &mut event_r,
            render_seq: &mut self.seq,
            after_instrument: None,
        };
        #[cfg_attr(feature = "rt-assert", expect(unused_mut))]
        let mut render = || {
            crate::launcher::render::render_row_audio(
                renderer, 0, row, &mut l, &mut r, self.beat, self.bpm, SR, BLOCK as u32, self.transpose, &mut state,
            );
        };
        // `make test-rt` では、録音中のメモリから鳴らす経路も確保しないことを見る。
        #[cfg(feature = "rt-assert")]
        assert_no_alloc::assert_no_alloc(render);
        #[cfg(not(feature = "rt-assert"))]
        render();
        self.beat += BLOCK as f64 * f64::from(self.bpm) / (60.0 * f64::from(SR));
        out.extend(l.iter().zip(&r).map(|(a, b)| [*a, *b]));
    }
}

fn write(writer: &mut TakeMemoryWriter, from: usize, to: usize) {
    writer.append((from..to).flat_map(|i| [recorded(0, i), recorded(1, i)]));
}

/// 区切りの瞬間には尻がまだ届いておらず、1 周目の途中で届く。2 周目の途中で本物のセルに替わり、曲の側のパスも (録り終えて
/// 名前が変わって) 替わる。それでも、全部そろった素材を始めから鳴らした音と 1 サンプルも違わない。替わった後は表から外れて
/// いて、次の編集でもメモリを持ち続ける。
///
/// 120 BPM は 1 小節がちょうど整数フレーム、123 BPM は端数が出る。移調は「無し」「録ったときと同じ +2 (素通し)」
/// 「+2 で録って後で +3 (スペクトルエンジンを通る)」。
#[test]
fn 録音中のメモリから鳴らして本物のセルに替えても音が跳ばない() {
    for (bpm, transpose) in [120.0_f32, 123.0].into_iter().flat_map(|b| [(b, (0, 0)), (b, (2, 2)), (b, (3, 2))]) {
        let case = format!("{bpm} BPM / 移調 {transpose:?}");
        let bar = 4.0 * 60.0 * f64::from(SR) / f64::from(bpm);
        // 録音は区切りの 2 フレーム先まで。
        let frames = bar.ceil() as usize + 2;
        let temp = song(bpm, transpose, 0, LIMIT, "/take.unfinished.wav");
        let real = song(bpm, transpose, 5, frames as u64, "/take.wav");
        let blocks = (3.5 * bar) as usize / BLOCK;

        let planes = (0..2).map(|ch| (0..frames).map(|i| recorded(ch, i)).collect()).collect();
        let whole = Arc::new(AudioSourceBuffer::decoded("/take.wav".into(), SR, planes));
        let whole = AudioClipRenderer::new(Vec::new(), HashMap::from([(SOURCE, whole)]));
        let whole = compile(&real, &whole, &RecordingSources::default());
        let (mut row, mut want) = (Row::new(bpm, transpose.0), Vec::new());
        (0..blocks).for_each(|_| row.next(&whole, &mut want));

        let (memory, mut writer) = TakeMemory::allocate(SR, 2, BORROWED).unwrap();
        let mut table = RecordingSources::default().with(SOURCE, CELL, memory);
        let mut renderer = compile(&temp, &AudioClipRenderer::empty(), &table);
        table = table.settled(&temp).expect("仮のセルが載った");
        let late = frames - 1_500;
        write(&mut writer, 0, late);
        let (mut row, mut heard) = (Row::new(bpm, transpose.0), Vec::new());
        for k in 0..blocks {
            if k == blocks / 7 {
                write(&mut writer, late, frames);
            }
            if k == blocks / 2 {
                renderer = compile(&real, &renderer, &table);
                table = table.settled(&real).expect("本物になった");
                assert!(table.get(SOURCE).is_none(), "{case}: 本物になったら表から外す");
            }
            if k == blocks * 3 / 4 {
                renderer = compile(&real, &renderer, &table);
            }
            row.next(&renderer, &mut heard);
        }
        assert!(want.iter().any(|s| s[0].abs() > 0.3), "{case}: 前提: 鳴っている");
        let off = heard.iter().zip(&want).position(|(a, b)| a != b);
        assert_eq!(off.map(|i| (i, heard[i], want[i])), None, "{case}: 違う音の位置");
        if transpose.0 == transpose.1 {
            assert!((0..bar as usize).all(|i| heard[i] == [recorded(0, i), recorded(1, i)]), "{case}: 1 周目は録ったとおり");
        }
    }
}

/// まだ録れていない所は無音で、後から届けば、その先は届いた音が正しい位置で鳴る。
#[test]
fn 録れていない所は無音() {
    let (memory, mut writer) = TakeMemory::allocate(SR, 2, BORROWED).unwrap();
    let table = RecordingSources::default().with(SOURCE, CELL, memory);
    let renderer = compile(&song(120.0, (0, 0), 0, LIMIT, "/take.unfinished.wav"), &AudioClipRenderer::empty(), &table);
    let (mut row, mut heard) = (Row::new(120.0, 0), Vec::new());
    row.next(&renderer, &mut heard);
    write(&mut writer, 0, 2 * BLOCK - 100);
    row.next(&renderer, &mut heard);
    write(&mut writer, 2 * BLOCK - 100, 4 * BLOCK);
    row.next(&renderer, &mut heard);
    let want = |i: usize| [recorded(0, i), recorded(1, i)];
    for (i, s) in heard.iter().enumerate() {
        let recorded = (BLOCK..2 * BLOCK - 100).contains(&i) || i >= 2 * BLOCK;
        assert_eq!(*s, if recorded { want(i) } else { [0.0; 2] }, "frame {i}");
    }
}

/// 表から外れるのは、本物になったときと、一度載ったセルが無くなったとき。まだ載っていない録音は残る。
#[test]
fn 表は仮のセルが曲にある間だけ持つ() {
    let take = || TakeMemory::allocate(SR, 1, 16).unwrap().0;
    let temp = song(120.0, (0, 0), 0, LIMIT, "/take.unfinished.wav");
    let empty = Song { tracks: Vec::new(), ..temp.clone() };
    let table = RecordingSources::default().with(SOURCE, CELL, take());
    assert!(table.settled(&empty).is_none(), "まだ載っていない録音は残る");
    let table = table.settled(&temp).unwrap();
    assert!(table.get(SOURCE).is_some());
    assert!(table.settled(&temp).is_none(), "変わらない曲では作り直さない");
    assert!(table.settled(&empty).unwrap().get(SOURCE).is_none(), "消えたセルの録音は外す");
    assert!(table.without(SOURCE).get(SOURCE).is_none());
}

/// clip の番号はトラックごとに 1 から振るので、別のトラックに同じ番号のセルがある。そのセルが本物でも、先に本物になっても、
/// こちらの録音は外れない。
#[test]
fn 別のトラックの同じ番号のセルとは取り違えない() {
    let take = || TakeMemory::allocate(SR, 1, 16).unwrap().0;
    // トラックごとの、同じ番号のセルの列 (`0` = 仮)。
    let song = |scenes: [u32; 2]| {
        let mut song = song(120.0, (0, 0), scenes[0], LIMIT, "/take.unfinished.wav");
        let mut other = song.tracks[0].clone();
        other.id = CELL.track_id + 1;
        other.session_clips[0].scene_id = scenes[1];
        song.tracks.push(other);
        song
    };
    let table = RecordingSources::default().with(SOURCE, CELL, take());
    let table = table.settled(&song([0, 5])).expect("仮のセルが載った");
    assert!(table.get(SOURCE).is_some(), "隣のトラックには前から本物のセルがある");

    let table = table.with(SOURCE + 1, ClipKey { track_id: CELL.track_id + 1, ..CELL }, take());
    let table = table.settled(&song([0, 0])).expect("2 つ目も載った");
    for (scenes, held) in [([0, 5], [true, false]), ([5, 0], [false, true])] {
        let next = table.settled(&song(scenes)).expect("片方が本物になった");
        assert_eq!([SOURCE, SOURCE + 1].map(|id| next.get(id).is_some()), held, "{scenes:?}");
    }
}
