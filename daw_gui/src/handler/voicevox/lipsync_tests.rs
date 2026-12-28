//! 口は **声が鳴る所で、鳴っている間だけ** 動く: phoneme query の発注 ([`collect_lipsync_queries`]) から口の生成
//! ([`place_mouths`]) まで通す (HTTP の代わりに決まった音素列を返す)。

use super::*;
use common::model::{ClipContent, MidiContent, MouthMap, Note, Scene, SessionClip, Song, TextContent, Track};
use common::voicevox::{FRAME_RATE, Phoneme};

const VOICE: u32 = 1;
const MOUTH: u32 = 2;
/// 「あ」の口の画像。
const OPEN: u32 = 5;

/// 立ち絵のグループ。
const GROUP: u32 = 3;

/// 声のトラック (id 1、口パク先 = 2) に `clips` を置いた曲。120 BPM = 1 拍 0.5 秒。
fn song_with(clips: Vec<(Clip, ClipContent)>) -> Song {
    let mut song = Song { bpm: 120.0, ..Song::default() };
    let clips = clips.into_iter().zip(1..).map(|((clip, content), id)| {
        Clip { id, content_id: song.alloc_content(content, String::new()), ..clip }
    });
    let clips = clips.collect();
    song.tracks = vec![
        Track { id: VOICE, lipsync_target_track: Some(MOUTH), clips, next_clip_id: 10, ..Track::default() },
        Track { id: MOUTH, mouth_map: Some(MouthMap { a: OPEN, closed: 9, ..MouthMap::default() }), ..Track::default() },
    ];
    song
}

/// 口と同じグループに、拍 0 から `end` まで立ち絵を出す。
fn show_face(song: &mut Song, end: f64) {
    let content_id = song.alloc_content(ClipContent::Image(Default::default()), String::new());
    let face = Clip { id: 1, content_id, ..window(0.0, 0.0, end) };
    song.tracks.push(Track { id: GROUP, ..Track::default() });
    song.tracks.push(Track { id: 4, parent_group_id: Some(GROUP), clips: vec![face], ..Track::default() });
    song.track_by_id_mut(MOUTH).expect("口").parent_group_id = Some(GROUP);
}

fn window(start_beat: f64, content_offset_beats: f64, length_beats: f64) -> Clip {
    Clip { start_beat, length_beats, content_offset_beats, ..Clip::default() }
}

fn talk() -> ClipContent {
    ClipContent::Text(TextContent { text: "あ".into(), ..TextContent::default() })
}

fn sing(starts: &[f64]) -> ClipContent {
    let note = |&start_beat| Note { start_beat, duration_beats: 1.0, pitch: 64, ..Note::default() };
    ClipContent::Midi(MidiContent { notes: starts.iter().map(note).collect(), ..MidiContent::default() })
}

/// 発注した声が全部「`beats` 拍ぶんの『あ』」だったとして口を作り直し、開いている所 `(開始, 終わり)` を返す。
/// `cell` = その列のセル (`None` = アレンジ)。
fn mouths(song: &mut Song, beats: f64, cell: Option<u32>) -> Vec<(f64, f64)> {
    let phoneme = Phoneme { phoneme: "a".into(), frame_length: (beats * 0.5 * FRAME_RATE).round() as u32 };
    let results = collect_lipsync_queries(song, MOUTH).into_iter();
    let results = results.map(|q| LipsyncClipResult { place: q.place, phonemes: vec![phoneme.clone()] }).collect();
    place_mouths(song, MOUTH, 120.0, results);
    let mouth = song.track_by_id(MOUTH).expect("口");
    let clip = match cell {
        Some(scene_id) => mouth.session_clip(scene_id).map(|c| &c.clip),
        None => mouth.clips.first(),
    };
    let Some(clip) = clip else { return Vec::new() };
    let events = song.clip_contents[&clip.content_id].image_events().expect("画像");
    let round = |beat: f64| (beat * 10.0).round() / 10.0;
    let open = events.iter().filter(|e| e.source_id == OPEN);
    open.map(|e| clip.content_to_song_beat(e.event_start_in_clip_beats)).zip(events.iter().filter(|e| e.source_id == OPEN))
        .map(|(start, e)| (round(start), round(start + e.event_length_beats)))
        .collect()
}

/// 読み上げは窓の頭から始まり (左端を外へ伸ばせば、そこから読む)、窓の終わりでは切られない。口も、立ち絵が映っている間は
/// 最後まで動く。クリップも立ち絵も無い所へは出さない (顔の無い所に口が残り、曲の終わりも後ろへ動く)。
#[test]
fn 口は読み上げの頭から_立ち絵が映っている間は最後まで動く() {
    let mut song = song_with(vec![(window(4.0, -4.0, 8.0), talk())]);
    assert_eq!(mouths(&mut song, 2.0, None), [(4.0, 6.0)]);
    for (face, end) in [(None, 6.0), (Some(5.0), 6.0), (Some(6.5), 6.5), (Some(8.0), 7.0)] {
        let mut song = song_with(vec![(window(4.0, 0.0, 2.0), talk())]);
        face.into_iter().for_each(|face| show_face(&mut song, face));
        assert_eq!(mouths(&mut song, 3.0, None), [(4.0, end)], "3 拍の読み上げ、クリップは拍 6 まで、立ち絵は {face:?} まで");
        assert_eq!(song.track_by_id(MOUTH).expect("口").clips[0].song_window().1, face.unwrap_or(end).max(end));
    }
}

/// 前の読み上げが次のクリップに掛かったら、次の声が鳴っている間はその口を見せる。上のトラックの声はいつも勝つ。
#[test]
fn 声が重なったら後から始まる声の口を見せる() {
    let mut song = song_with(vec![(window(0.0, 0.0, 2.0), talk()), (window(2.0, 0.0, 2.0), talk())]);
    show_face(&mut song, 8.0);
    let place = |q: &LipsyncQuery| (q.place.head_beat, q.place.priority);
    assert_eq!(collect_lipsync_queries(&song, MOUTH).iter().map(place).collect::<Vec<_>>(), [(0.0, 0), (2.0, 0)]);
    let phonemes = |shape: &str| vec![Phoneme { phoneme: shape.into(), frame_length: (1.5 * FRAME_RATE) as u32 }];
    let results = collect_lipsync_queries(&song, MOUTH).into_iter().zip(["a", "i"]);
    let results = results.map(|(q, shape)| LipsyncClipResult { place: q.place, phonemes: phonemes(shape) }).collect();
    song.track_by_id_mut(MOUTH).expect("口").mouth_map.as_mut().expect("口の形").i = 6;
    place_mouths(&mut song, MOUTH, 120.0, results);
    let clip = &song.track_by_id(MOUTH).expect("口").clips[0];
    let shown = |beat: f64| {
        let events = song.clip_contents[&clip.content_id].image_events().expect("画像");
        let hit = |e: &&common::model::ImageEvent| {
            let start = clip.content_to_song_beat(e.event_start_in_clip_beats);
            start <= beat && beat < start + e.event_length_beats
        };
        events.iter().find(hit).map(|e| e.source_id)
    };
    assert_eq!([1.0, 2.5, 4.5].map(shown), [Some(OPEN), Some(6), Some(6)]);
}

/// ミュートしたクリップと note は歌わず、口も動かず、合成にも送らない (合成した声は再生位置から通しで読まれるので、
/// 載せると鳴ってしまう)。
#[test]
fn ミュートした声は合成せず口も動かない() {
    let mut song = song_with(vec![(window(0.0, 0.0, 4.0), sing(&[0.0, 2.0])), (window(8.0, 0.0, 4.0), talk())]);
    let voices = |song: &Song| {
        let clips = song.tracks[0].clips.iter();
        let transpose = TrackTranspose::written(song);
        let sung = clips.clone().flat_map(|c| collect_sing_metadata(song, c, 0.0, &transpose, true)).map(|n| n.start_beat);
        let read = clips.filter_map(|c| collect_talk_metadata(song, c, 0.0)).map(|t| t.start_beat);
        (sung.collect::<Vec<_>>(), read.collect::<Vec<_>>())
    };
    assert_eq!(voices(&song), (vec![0.0, 2.0], vec![8.0]));
    let fingerprint = AppData::lipsync_input_fingerprint(&song, MOUTH);

    let id = song.tracks[0].clips[0].content_id;
    song.clip_contents.get_mut(&id).and_then(ClipContent::notes_mut).expect("ノート")[0].muted = true;
    song.tracks[0].clips[1].muted = true;
    assert_eq!(voices(&song), (vec![2.0], vec![]));
    let heads = |song: &Song| collect_lipsync_queries(song, MOUTH).iter().map(|q| q.place.head_beat).collect::<Vec<_>>();
    assert_eq!(heads(&song), [common::voicevox::sing_head_beat(2.0, 120.0)]);
    assert_ne!(AppData::lipsync_input_fingerprint(&song, MOUTH), fingerprint, "ミュートで作り直す");
    song.tracks[0].clips[0].muted = true;
    assert_eq!((voices(&song), heads(&song)), ((vec![], vec![]), vec![]));
}

/// セルの口は撃った瞬間を 0 として数え、ループの終わりで切れる (声もそこで頭へ戻る)。
#[test]
fn セルの口は位相で数えてループの終わりで切れる() {
    let mut song = song_with(vec![]);
    song.scenes.push(Scene::new(7));
    let content_id = song.alloc_content(sing(&[0.0, 3.0]), String::new());
    // 窓は content の拍 2 から 4 拍 = 位相 1 でノートが始まる。
    let clip = Clip { id: 3, content_id, ..window(0.0, 2.0, 4.0) };
    song.tracks[0].session_clips.push(SessionClip { scene_id: 7, clip, launch: Default::default() });
    let rest = common::voicevox::frames_to_beats(f64::from(common::voicevox::REST_FRAMES), 120.0);
    let head = ((1.0 - rest) * 10.0).round() / 10.0;
    assert_eq!(mouths(&mut song, 2.0, Some(7)), [(head, head + 2.0)]);
    assert_eq!(mouths(&mut song, 8.0, Some(7)), [(head, 4.0)]);
    assert!(song.track_by_id(MOUTH).expect("口").clips.is_empty(), "アレンジには出ない");
}
