//! 口は **声が鳴る所で、鳴っている間だけ** 動く: phoneme query の発注 ([`collect_lipsync_queries`]) から口の生成
//! ([`place_mouths`]) まで通す (HTTP の代わりに決まった音素列を返す)。

use super::super::{collect_sing_metadata, collect_talk_metadata};
use super::*;
use crate::device_addr::LoadedDeviceInfo;
use common::model::{Device, MidiContent, PluginInstance, Note, Scene, Section, SessionClip, TextContent};
use common::plugin_db::BUILTIN_ID_VOICEVOX as VOX;
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use common::protocol::InstanceToken;
use common::voicevox::{FRAME_RATE, Phoneme};
use common::voicevox_phrase::DEFAULT_CHUNK_SECS;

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

/// 歌の問い合わせが、最初のノートの手前に取る余白 (拍)。
fn sing_pad() -> f64 {
    frames_to_beats(PHRASE_PAD_FRAMES as f64, 120.0)
}

fn queries(song: &Song) -> Vec<LipsyncQuery> {
    collect_lipsync_queries(song, MOUTH, DEFAULT_CHUNK_SECS)
}

fn fingerprint(song: &Song) -> u64 {
    LipsyncOrder::new(song, MOUTH, DEFAULT_CHUNK_SECS).fingerprint
}

/// 発注した声が全部「`beats` 拍ぶんの『あ』」だったとして口を作り直し、開いている所 `(開始, 終わり)` を返す。
/// `cell` = その列のセル (`None` = アレンジ)。
fn mouths(song: &mut Song, beats: f64, cell: Option<u32>) -> Vec<(f64, f64)> {
    let phoneme = Phoneme { phoneme: "a".into(), frame_length: (beats * 0.5 * FRAME_RATE).round() as u32 };
    let results = queries(song).into_iter();
    let results = results.map(|q| LipsyncClipResult { place: q.place, phonemes: vec![phoneme.clone()] }).collect();
    place_mouths(song, MOUTH, results);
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
    assert_eq!(queries(&song).iter().map(place).collect::<Vec<_>>(), [(0.0, 0), (2.0, 0)]);
    let phonemes = |shape: &str| vec![Phoneme { phoneme: shape.into(), frame_length: (1.5 * FRAME_RATE) as u32 }];
    let results = queries(&song).into_iter().zip(["a", "i"]);
    let results = results.map(|(q, shape)| LipsyncClipResult { place: q.place, phonemes: phonemes(shape) }).collect();
    song.track_by_id_mut(MOUTH).expect("口").mouth_map.as_mut().expect("口の形").i = 6;
    place_mouths(&mut song, MOUTH, results);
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
    let before = fingerprint(&song);

    let id = song.tracks[0].clips[0].content_id;
    song.clip_contents.get_mut(&id).and_then(ClipContent::notes_mut).expect("ノート")[0].muted = true;
    song.tracks[0].clips[1].muted = true;
    assert_eq!(voices(&song), (vec![2.0], vec![]));
    let heads = |song: &Song| queries(song).iter().map(|q| q.place.head_beat).collect::<Vec<_>>();
    assert_eq!(heads(&song), [2.0 - sing_pad()]);
    assert_ne!(fingerprint(&song), before, "ミュートで作り直す");
    song.tracks[0].clips[0].muted = true;
    assert_eq!((voices(&song), heads(&song)), ((vec![], vec![]), vec![]));
}

/// セルの口は撃った瞬間を 0 として数え、ループの終わりで切れる (声もそこで頭へ戻る)。
#[test]
fn セルの口は位相で数えてループの終わりで切れる() {
    let mut song = song_with(vec![]);
    song.scenes.push(Scene::new(7));
    let content_id = song.alloc_content(sing(&[0.0, 3.0]), String::new());
    // 窓は content の拍 1 から 4 拍 = 位相 2 でノートが始まる。
    let clip = Clip { id: 3, content_id, ..window(0.0, 1.0, 4.0) };
    song.tracks[0].session_clips.push(SessionClip { scene_id: 7, clip, launch: Default::default() });
    let head = ((2.0 - sing_pad()) * 10.0).round() / 10.0;
    assert_eq!(mouths(&mut song, 2.0, Some(7)), [(head, head + 2.0)]);
    assert_eq!(mouths(&mut song, 8.0, Some(7)), [(head, 4.0)]);
    assert!(song.track_by_id(MOUTH).expect("口").clips.is_empty(), "アレンジには出ない");
}

/// クリップの境目で歌は途切れない。長い音の途中で分けた 2 つのクリップ (後ろの片の歌詞は「ー」) も、声と同じ 1 つの
/// フレーズとして聞く (別々に聞くと、「ー」が前の母音を失い、境目に声には無い休符が入る)。
#[test]
fn 音の途中で分けたクリップは声と同じフレーズで聞く() {
    let note = |id: u32, start_beat: f64, lyric: &str| {
        Note { id, start_beat, duration_beats: 2.0, pitch: 64, lyric: Some(lyric.into()), ..Note::default() }
    };
    let notes = vec![note(1, 0.0, "か"), note(2, 2.0, "ー")];
    let midi = ClipContent::Midi(MidiContent { notes, ..MidiContent::default() });
    let mut song = song_with(vec![(window(0.0, 0.0, 2.0), midi)]);
    let left = song.tracks[0].clips[0].clone();
    song.tracks[0].clips.push(Clip { id: 2, content_id: left.content_id, ..window(2.0, 2.0, 2.0) });
    let [query] = &queries(&song)[..] else { panic!("1 つのはず") };
    assert_eq!(query.place.head_beat, -sing_pad());
    let LipsyncVoice::Sing { phrase, .. } = &query.voice else { panic!("歌のはず") };
    assert_eq!((phrase.start_beat, phrase.end_beat), (0.0, 4.0));
    assert_eq!(phrase.clip_ids, [1, 2]);
}

/// 口パクを発注した直後の app と、その発注。
fn app_waiting_for_mouth() -> (AppData, LipsyncTicket) {
    let mut song = song_with(vec![(window(0.0, 0.0, 4.0), talk())]);
    show_face(&mut song, 8.0);
    let mut app = crate::test_support::headless_app();
    app.edit_song(|s| *s = song);
    app.flush_song_sync();
    (app.cur.pvv.lipsync_settling, app.cur.pvv.lipsync_due) = (false, Default::default());
    let order = order_for_mouth(&mut app);
    (app, order)
}

/// いまの曲から口パクを発注したことにする。
fn order_for_mouth(app: &mut AppData) -> LipsyncTicket {
    let order = Arc::new(app.lipsync_order(MOUTH).fingerprint);
    let ticket = LipsyncTicket::of(&order);
    app.cur.pvv.lipsync_inflight.insert(MOUTH, order);
    ticket
}

/// `order` の結果 (全部「あ」、`answered` でなければ聞けなかった) を届ける。
fn deliver(app: &mut AppData, order: &LipsyncTicket, answered: bool) {
    deliver_as(app, order, answered, false);
}

fn deliver_as(app: &mut AppData, order: &LipsyncTicket, answered: bool, guessed: bool) {
    let phonemes = vec![Phoneme { phoneme: "a".into(), frame_length: 40 }];
    let clips = queries(app.cur.song_doc.song()).into_iter();
    let clips = clips.map(|q| LipsyncClipResult { place: q.place, phonemes: phonemes.clone() }).collect();
    let (project, clips, order) = (app.pk(), answered.then_some(clips), order.clone());
    app.handle_event(AppEvent::LipsyncGenerated { project, target_track_id: MOUTH, order, clips, guessed });
}

/// 口が置かれているか。
fn has_mouth(app: &AppData) -> bool {
    generated_mouth(app.cur.song_doc.song(), MOUTH).next().is_some()
}

/// 口が、いまの入力から作ったものとして記録されているか。
fn is_latest(app: &AppData) -> bool {
    app.cur.pvv.lipsync_fingerprints.get(&MOUTH) == Some(&app.lipsync_order(MOUTH).fingerprint)
}

fn say(app: &mut AppData, text: &str) {
    let text = text.to_owned();
    app.edit_song(|s| {
        let id = s.tracks[0].clips[0].content_id;
        let Some(ClipContent::Text(t)) = s.clip_contents.get_mut(&id) else { panic!("読み上げのはず") };
        t.text = text;
    });
}

/// 返事を待つ間に入力でない編集 (名前や音量) が入っても、結果を使う (捨てると、次に歌を直すまで口が古いまま残る)。
#[test]
fn 待つ間に別の編集が入っても口を置く() {
    let (mut app, order) = app_waiting_for_mouth();
    app.edit_song(|s| s.tracks[0].name = "改名".into());
    app.flush_song_sync();
    deliver(&mut app, &order, true);
    assert!(has_mouth(&app) && is_latest(&app));
    assert!(!app.lipsync_target_generating(MOUTH));
}

/// 発注し直したら (直して戻し、同じ入力になったときも)、前の発注の返事は捨てて待ち続ける。別の曲を開いたら、どの結果も
/// 使わない。
#[test]
fn いま待っていない発注の結果は使わない() {
    let (mut app, order) = app_waiting_for_mouth();
    let newer = order_for_mouth(&mut app);
    for answered in [true, false] {
        deliver(&mut app, &order, answered);
        assert!(!has_mouth(&app));
        assert!(app.lipsync_target_generating(MOUTH));
    }
    app.cancel_pending_lipsync_regen();
    deliver(&mut app, &newer, true);
    assert!(!has_mouth(&app));
}

/// 声が無いうちに別に聞いた音素で作った口は、声ができたら作り直す。断られた声のままなら、口もそのまま。
#[test]
fn 声より先に作った口は声ができたら作り直す() {
    const DEVICE: u64 = 77;
    for (guessed, all_sung, remade) in [(true, true, true), (true, false, false), (false, true, false)] {
        let (mut app, order) = app_waiting_for_mouth();
        app.edit_song(|s| {
            let vox = PluginInstance::with_ports(VOX.into(), PluginFormat::Builtin, PortConfig::default());
            s.tracks[0].devices.push(Device::Plugin(PluginInstance { id: DEVICE, ..vox }));
        });
        let loaded = LoadedDeviceInfo { plugin_id_str: VOX.into(), token: InstanceToken(1) };
        app.cur.pipc.loaded_devices.insert(DEVICE, loaded);
        deliver_as(&mut app, &order, true, guessed);
        assert!(has_mouth(&app) && is_latest(&app));
        app.lipsync_voice_ready(DEVICE, all_sung);
        assert_eq!(!is_latest(&app), remade, "{guessed} {all_sung}");
    }
}

/// 待つ間に入力が変わった結果は、編集が落ち着く前に届いても置かない (直す前の声の口になる)。
#[test]
fn 待つ間に入力が変わった結果は置かない() {
    let (mut app, order) = app_waiting_for_mouth();
    say(&mut app, "い");
    app.flush_song_sync();
    deliver(&mut app, &order, true);
    assert!(!has_mouth(&app) && !is_latest(&app));
    assert!(app.cur.pvv.lipsync_due.contains(&MOUTH), "作り直す用が残っていない");
}

/// 聞けない声があったら、いまの口を残し、最新とは記録しない (次に見に行ったとき、聞き直す)。
#[test]
fn 聞けなかったら口を残して聞き直す() {
    let (mut app, order) = app_waiting_for_mouth();
    deliver(&mut app, &order, true);
    say(&mut app, "い");
    let order = order_for_mouth(&mut app);
    deliver(&mut app, &order, false);
    assert!(!app.lipsync_target_generating(MOUTH));
    assert!(has_mouth(&app) && !is_latest(&app));
}

/// 書き出しの間は曲に書けない。届いた結果は捨てず、済んだら作り直す用として残す。
#[test]
fn 書き出し中に届いた結果は後で作り直す() {
    let (mut app, order) = app_waiting_for_mouth();
    app.cur.transport.export_stage = Some(crate::app_types::ExportStage::AudioRender { done: 0, total: 0 });
    let status = app.ui_ephemeral.status_message.clone();
    deliver(&mut app, &order, true);
    assert!(!has_mouth(&app));
    assert!(app.cur.pvv.lipsync_due.contains(&MOUTH));
    assert_eq!(app.ui_ephemeral.status_message, status, "編集を断った知らせは出さない");
}

/// undo は口も曲と一緒に戻す。戻った口は、いまの声から作ったものとは限らない: 歌詞を直した後、口ができる前に別の編集を
/// して、口ができてからその編集を戻すと、直す前の口が出てくる。
#[test]
fn undoで戻った口は作り直す() {
    let (mut app, order) = app_waiting_for_mouth();
    deliver(&mut app, &order, true);
    say(&mut app, "い");
    app.edit_song(|s| s.tracks[0].name = "改名".into());
    let order = order_for_mouth(&mut app);
    // 前と違う口にする。
    app.handle_event(AppEvent::LipsyncGenerated {
        project: app.pk(),
        target_track_id: MOUTH,
        order,
        clips: Some(Vec::new()),
        guessed: false,
    });
    assert!(is_latest(&app));
    app.undo();
    assert_eq!(app.cur.song_doc.song().tracks[0].name, "");
    assert!(!is_latest(&app), "直す前の口を最新とみなした");
}

/// 作り直す前に保存した口には古い世代の印が付き、開いたときに作り直す。最新の口は、開いただけでは作り直さない。
#[test]
fn 作り直す前に保存した口は開いたときに作り直す() {
    let (mut app, order) = app_waiting_for_mouth();
    deliver(&mut app, &order, true);
    let outdated = |app: &AppData| has_outdated_lipsync(app.song_to_save().track_by_id(MOUTH).expect("口"));
    assert!(!outdated(&app));
    say(&mut app, "い");
    assert!(outdated(&app));
    assert!(!has_outdated_lipsync(app.cur.song_doc.song().track_by_id(MOUTH).expect("口")), "開いている曲は変えない");
}

/// 歌の無いセクション [4, 6) と [6, 8) を入れ替える。
fn swap_silent_sections(app: &mut AppData) {
    let section = |id, start_beat| Section { id, name: String::new(), color: [0.0; 3], start_beat, len_beats: 2.0 };
    app.edit_song(|s| s.sections = vec![section(1, 4.0), section(2, 6.0)]);
    app.handle_event(AppEvent::Section(crate::event_section::SectionEvent::Move { id: 1, start: 6.0 }));
    app.flush_song_sync();
}

fn generated_clips(app: &AppData) -> Vec<Clip> {
    generated_mouth(app.cur.song_doc.song(), MOUTH).map(|(clip, _)| clip.clone()).collect()
}

/// 歌の無いセクションを入れ替えると、口の clip は境目で割れるが、口を決める入力は変わらないので作り直しは来ない。それでも
/// 1 本のままにする (割れたまま保存すると、開いただけで畳まれて '*' が付く)。クリップに付けたものは残り、Ctrl+Z 1 回で戻る。
#[test]
fn 時間を動かしても口は1本のまま() {
    let (mut app, order) = app_waiting_for_mouth();
    deliver(&mut app, &order, true);
    app.edit_song(|song| {
        let clip = &mut song.track_by_id_mut(MOUTH).expect("口").clips[0];
        (clip.muted, clip.color) = (true, Some([0.1, 0.2, 0.3]));
        let content_id = clip.content_id;
        song.clip_content_names.insert(content_id, "主役の口".into());
    });
    app.flush_song_sync();
    let shown = |app: &AppData| shown_open_mouths(app.cur.song_doc.song(), MOUTH);
    let look = |c: &Clip| (c.id, c.song_window(), c.muted, c.color);
    let (before, open) = (generated_clips(&app), shown(&app));
    assert!(before.len() == 1 && !open.is_empty());

    swap_silent_sections(&mut app);
    assert!(is_latest(&app), "前提: 入力は変わらない");
    let after = generated_clips(&app);
    assert_eq!((after.iter().map(look).collect::<Vec<_>>(), shown(&app)), (vec![look(&before[0])], open));
    assert_eq!(app.cur.song_doc.song().clip_content_names[&after[0].content_id], "主役の口");
    let epoch = app.cur.song_doc.sync_epoch();
    app.normalize_lipsync_clips_on_load();
    assert_eq!(app.cur.song_doc.sync_epoch(), epoch, "開いただけで変わる");

    app.undo();
    app.flush_song_sync();
    assert_eq!(app.cur.song_doc.song().sections.iter().map(|s| s.start_beat).collect::<Vec<_>>(), [4.0, 6.0]);
    assert_eq!(generated_clips(&app), before);
}

/// つなぐと画像の調整が消える口と、一部を消した口は、曲を送るときに触らない。
#[test]
fn 手を入れた口と消した隙間はつながない() {
    let (mut app, order) = app_waiting_for_mouth();
    deliver(&mut app, &order, true);
    app.edit_song(|song| {
        let id = song.track_by_id(MOUTH).expect("口").clips[0].content_id;
        let Some(ClipContent::Image(image)) = song.clip_contents.get_mut(&id) else { panic!("画像") };
        image.events.iter_mut().for_each(|e| e.opacity = 0.5);
    });
    swap_silent_sections(&mut app);
    let song = app.cur.song_doc.song();
    let mut events = generated_mouth(song, MOUTH).filter_map(|(_, content)| content?.image_events()).flatten();
    assert!(events.all(|e| e.opacity == 0.5), "画像の調整が消えた");

    let (mut app, order) = app_waiting_for_mouth();
    deliver(&mut app, &order, true);
    app.edit_song(|song| song.carve_clip_range(MOUTH, 5.0, 6.0, None));
    app.flush_song_sync();
    assert_eq!(generated_clips(&app).iter().map(Clip::song_window).collect::<Vec<_>>(), [(0.0, 5.0), (6.0, 8.0)]);
}
