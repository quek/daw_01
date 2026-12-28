//! handler::voicevox::lipsync — 口パク (lip-sync) の発注と受け取り (docs/plan_pakupaku.md §7)。
//!
//! 口パクは声から作る派生データ。出力先 (口 track) ごとに、そこへ声を送るトラック全部の音素を集め、口の画像の並び
//! (`auto_lipsync` の clip / セル) を丸ごと作り直す。曲を目標形へ畳むのは [`super::mouth_rebuild`]。
//!
//! ## いつ作り直すか
//!
//! 作り直すのは、いまの曲の入力 ([`LipsyncOrder::fingerprint`]) が、いまの口を作った入力
//! (`ProjectVoicevox::lipsync_fingerprints`) と違う出力先だけ。発注するのは [`AppData::resume_lipsync`] 1 か所で、
//! ほかは「見に行く用がある」(`ProjectVoicevox::lipsync_due`) と印を付ける。
//!
//! ## 音素は、声を作ったものを使う
//!
//! 歌の音素は、合成 (daw_plugin_host) がその声を作ったクエリから読む。別に聞いた音素では、子音の長さが声と違うことが
//! ある。だから声の合成が済むのを待つ。声が無いもの (VOICEVOX を読み込めなかった、エンジンに断られたなど) だけ、エンジンに
//! 聞く。そうして作った口は、後から声ができたら作り直す (`ProjectVoicevox::lipsync_guessed`)。
//!
//! 開いた曲の口は、保存したときの声から作ったままにする (開いただけで変更の印を付けない、r.md #9)。エンジンの版や塊の
//! 長さが変わると声は開いたときに作り直されるが、口は次に歌を編集したときに追いつく。

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use common::lipsync::{
    LipsyncContainer, MouthPlacement, has_outdated_lipsync, is_lipsync_source, lipsync_targets,
    merge_lipsync_events_by_priority, mouth_cell_shape, open_mouth_spans, tachie_body_range,
};
use common::model::{Clip, ClipContent, ImageSourceId, MouthMap, MouthShape, Song, Track};
use common::transpose::TrackTranspose;
use common::voicevox::{frames_to_beats, talk_pre_silence_frames};
use common::voicevox_phrase::{PHRASE_PAD_FRAMES, split_into_phrases};

use super::mouth_rebuild::{closed_mouth, join_mouths, rebuild_mouth_clip, rebuild_mouth_containers, split_mouths};
use super::{clip_reading, is_unreachable, sung_notes, synth_clips_with_base, talk_speaker};
use crate::app_types::LipsyncClipResult;
use crate::event::AppEvent;
use crate::state::project::LipsyncTicket;
use crate::state::{AppData, HistoryJump};
use crate::voicevox_client::{KnownPhonemes, LipsyncVoice, VoicevoxClient};
use crate::voicevox_engine::wait_until_ready;

/// 編集が落ち着くのを待つ間。
const QUIET_BEFORE_LIPSYNC: Duration = Duration::from_millis(400);

/// 口パクの問い合わせの順番。エンジンは 1 本ずつしか計算せず、頼んだ計算は取り消せない。並べて頼むと、要らなくなった
/// 計算の後ろで歌の合成が待たされる。
static LIPSYNC_TURN: Mutex<()> = Mutex::new(());

/// 出力先 1 つの口を作り直すのに要るもの。
pub(crate) struct LipsyncOrder {
    /// 口を決める入力全部の hash。**ここに入る値が変わったときだけ**作り直す (トラックの名前・色・音量などは入らない)。
    pub(crate) fingerprint: u64,
    queries: Vec<LipsyncQuery>,
}

/// 声 1 つと、その口の置き先。
struct LipsyncQuery {
    place: MouthPlacement,
    voice: LipsyncVoice,
}

impl LipsyncOrder {
    pub(crate) fn new(song: &Song, target_id: u32, chunk_secs: f32) -> Self {
        let queries = collect_lipsync_queries(song, target_id, chunk_secs);
        let mut h = DefaultHasher::new();
        song.bpm.to_bits().hash(&mut h);
        if let Some(m) = song.track_by_id(target_id).and_then(|t| t.mouth_map.as_ref()) {
            [m.a, m.i, m.u, m.e, m.o, m.n, m.closed].hash(&mut h);
        }
        // r.md #18: 閉じ口で埋める範囲は立ち絵 body clip の範囲に、各 event の aspect-fit rect は video 解像度に依る。
        if let Some((lo, hi)) = tachie_body_range(song, target_id) {
            [lo, hi].map(f64::to_bits).hash(&mut h);
        }
        song.video_resolution.hash(&mut h);
        for LipsyncQuery { place, voice } in &queries {
            (place.container, place.priority).hash(&mut h);
            [place.head_beat, place.end_beat].map(f64::to_bits).hash(&mut h);
            voice.hash(&mut h);
        }
        // 列ごとに作る口パクセルの形 (長さ + 写す発火設定)。落とすと、立ち絵セルを伸ばしたりローンチ量子化を変えても
        // 口パクセルが追従しない (歌と口の発火がズレたまま直らない)。
        for scene in &song.scenes {
            if let Some(shape) = mouth_cell_shape(song, target_id, scene.id) {
                let len_bits = shape.len_beats.to_bits();
                (scene.id, len_bits, shape.quantize, shape.looping, shape.legato).hash(&mut h);
            }
        }
        Self { fingerprint: h.finish(), queries }
    }
}

/// 口 track `target_id` へ声を送るトラック全部 (`docs/plan_voicevox_talk.md`) の、声 1 つずつ。
///
/// トラックの並び順を priority にし、重なりは [`place_mouths`] が上位優先で解決する。口の位置は声の頭 (= 合成 WAV の
/// 先頭、r.md #39)。アレンジの声はクリップの窓で切られずに最後まで鳴るので、立ち絵が映っている間は口も続ける。立ち絵より
/// 先へは出さない (顔の無い所に口だけを出さず、生成した口で曲も延ばさない)。ランチャーのセルは「撃った瞬間 = 0」の位相で
/// 数え、声が頭へ戻るループの終わりで切る。
fn collect_lipsync_queries(song: &Song, target_id: u32, chunk_secs: f32) -> Vec<LipsyncQuery> {
    let bpm = song.bpm;
    let face_end = tachie_body_range(song, target_id).map_or(0.0, |(_, end)| end);
    let mut queries = Vec::new();
    for (priority, src) in (0..).zip(&song.tracks) {
        if !is_lipsync_source(song, src, target_id) {
            continue;
        }
        // `clip` の声の口。拍は入れ物の座標 (セルなら位相)。
        let place = |clip: &Clip, head_beat: f64, voice_end: f64| {
            let (container, end_beat) = match src.session_clip_by_id(clip.id) {
                Some(cell) => (LipsyncContainer::Scene(cell.scene_id), clip.length_beats),
                None => (LipsyncContainer::Arrangement, voice_end.max(face_end)),
            };
            MouthPlacement { container, head_beat, end_beat, priority }
        };
        let clips = synth_clips_with_base(song, src, bpm);
        // 合成に渡すのと同じノートを、同じ所で割る。
        let notes = sung_notes(song, &clips, &TrackTranspose::of(song, src.id));
        let pad = frames_to_beats(PHRASE_PAD_FRAMES as f64, bpm);
        for phrase in split_into_phrases(&notes, bpm) {
            // セルは間を空けて並べてあるので、フレーズは 1 つのセルか、アレンジ (原点はどのクリップも 0) に収まる。
            let Some(&(clip, base)) = clips.iter().find(|(c, _)| phrase.clip_ids.contains(&c.id)) else {
                continue;
            };
            let place = place(clip, phrase.start_beat - base - pad, phrase.end_beat - base);
            queries.push(LipsyncQuery { place, voice: LipsyncVoice::Sing { phrase, bpm, chunk_secs } });
        }
        for &(clip, _) in &clips {
            let Some(text) = clip_reading(song, clip) else { continue };
            let speed_scale = clip.talk.unwrap_or_default().speed_scale;
            let pre = frames_to_beats(f64::from(talk_pre_silence_frames(speed_scale)), bpm);
            let place = place(clip, clip.start_beat - pre, clip.song_window().1);
            let voice = LipsyncVoice::Talk { text: text.text.clone(), speaker_id: talk_speaker(clip), speed_scale };
            queries.push(LipsyncQuery { place, voice });
        }
    }
    queries
}

/// 音素 `results` から、口 track `target_id` の口パクを作り直す。変わったら `true`。
///
/// 同じ口 track を使う声 (歌唱 Vox / 読み上げ Talk) の **開き口** を、置き先ごとに 1 本へ重ねる。勝つのは上のトラック、
/// 同じトラックでは後から始まる声 (前の読み上げが次のクリップに掛かっても、次の声の口を見せる)。これを立ち絵の範囲まで
/// 閉じ口で埋めて **1 本の連続 auto_lipsync clip** に畳む (r.md #17/#18)。声が 1 つも無ければ、立ち絵が映っている間の
/// 閉じ口だけになる。
fn place_mouths(song: &mut Song, target_id: u32, mut results: Vec<LipsyncClipResult>) -> bool {
    let Some(mouth_map) = song.track_by_id(target_id).and_then(|t| t.mouth_map.clone()) else {
        return false;
    };
    results.sort_by(|a, b| {
        (a.place.priority.cmp(&b.place.priority)).then(b.place.head_beat.total_cmp(&a.place.head_beat))
    });
    let mut spans: HashMap<LipsyncContainer, Vec<(f64, f64, u32, u32)>> = HashMap::new();
    for (order, r) in (0..).zip(&results) {
        let open = open_mouth_spans(&r.phonemes, &mouth_map, song.bpm, &r.place);
        spans.entry(r.place.container).or_default().extend(open.into_iter().map(|(s, e, img)| (s, e, img, order)));
    }
    let open = spans.into_iter().map(|(container, spans)| (container, merge_lipsync_events_by_priority(spans)));
    rebuild_mouth_containers(song, target_id, open.collect())
}

/// 声全部の音素を集める (背景 thread)。`None` = 1 つでも聞けなかったか、途中で要らなくなった (`wanted`)。`bool` は、声を
/// 作ったものでない音素が混ざっているか。
fn gather_phonemes(
    queries: Vec<LipsyncQuery>,
    wanted: impl Fn() -> bool,
) -> Option<(Vec<LipsyncClipResult>, bool)> {
    let known = |client: &VoicevoxClient| -> Vec<Option<KnownPhonemes>> {
        queries.iter().map(|q| client.known_phonemes(&q.voice)).collect()
    };
    let mut client = VoicevoxClient::open();
    let mut phonemes = known(&client);
    if phonemes.iter().any(Option::is_none) && !client.answers() {
        // 起こしたばかりのエンジンは、数秒立ち上がらない。前と版が違うかもしれないので、鍵から引き直す。
        wait_until_ready(&wanted);
        client = VoicevoxClient::open();
        phonemes = known(&client);
    }
    let mut clips = Vec::with_capacity(queries.len());
    let mut guessed = false;
    for (LipsyncQuery { place, voice }, known) in queries.into_iter().zip(phonemes) {
        let phonemes = if let Some(KnownPhonemes { phonemes, from_voice }) = known {
            guessed |= !from_voice;
            phonemes
        } else {
            guessed = true;
            let _turn = LIPSYNC_TURN.lock().unwrap_or_else(PoisonError::into_inner);
            if !wanted() {
                return None;
            }
            match client.ask_phonemes(&voice) {
                // 断られた声は鳴らないので、口も閉じておく (GPU のメモリ不足など、後で歌えることもある)。
                Ok(answer) => answer.unwrap_or_default(),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "口パク: 音素を聞けない");
                    return None;
                }
            }
        };
        clips.push(LipsyncClipResult { place, phonemes });
    }
    Some((clips, guessed))
}

/// 口 track `id` の生成物 (アレンジの clip と列のセル) と、その中身。
fn generated_mouth(song: &Song, id: u32) -> impl Iterator<Item = (&Clip, Option<&ClipContent>)> {
    let clips = song.track_by_id(id).into_iter().flat_map(Track::all_clips);
    clips.filter(|c| c.auto_lipsync).map(|c| (c, song.clip_contents.get(&c.content_id)))
}

/// 口 track `id` のアレンジに置いてある生成物が見せている **開き口** `(開始, 終わり, 画像)` (song-absolute)。
/// clip どうしが重なっていれば先の clip が勝つ (旧 per-clip 生成の並び)。
///
/// 閉じ口は載せない — 埋めるのは `rebuild_mouth_clip` で、ここで拾うと merge で開き口に勝ってしまう。
fn shown_open_mouths(song: &Song, id: u32) -> Vec<(f64, f64, u32)> {
    let Some(track) = song.track_by_id(id) else { return Vec::new() };
    let closed_id = closed_mouth(track);
    let mut spans: Vec<(f64, f64, u32, u32)> = Vec::new();
    for (order, clip) in (0..).zip(&track.clips) {
        let events = song.clip_contents.get(&clip.content_id).and_then(ClipContent::image_events);
        // clip は content への「窓」なので、 窓の外に隠れている event は見えていない = 存在しないものとして畳む。
        // clamp を忘れると、 端を trim した口 clip を開くたびに隠れ event が復活して目標形が現状と食い違い、
        // **開くだけで毎回 '*'** が付く (r.md #9)。
        let (lo, hi) = clip.song_window();
        let shown = events.into_iter().flatten().filter(|_| clip.auto_lipsync);
        spans.extend(shown.filter(|e| closed_id == 0 || e.source_id != closed_id).filter_map(|e| {
            let start = clip.content_to_song_beat(e.event_start_in_clip_beats);
            let (s, e_end) = (start.max(lo), (start + e.event_length_beats).min(hi));
            (e_end > s).then_some((s, e_end, e.source_id, order))
        }));
    }
    merge_lipsync_events_by_priority(spans)
}

impl AppData {
    fn lipsync_order(&self, target_id: u32) -> LipsyncOrder {
        LipsyncOrder::new(self.cur.song_doc.song(), target_id, self.voicevox_chunk_secs())
    }

    /// 口 track の口を作り直している最中か。
    pub fn lipsync_target_generating(&self, track_id: u32) -> bool {
        self.cur.pvv.lipsync_inflight.contains_key(&track_id)
    }

    /// 口パクの作り直しが残っているか。動画の書き出しは済むのを待つ ([`crate::handler::render_wait`])。
    pub(crate) fn lipsync_pending(&self) -> bool {
        let pvv = &self.cur.pvv;
        pvv.lipsync_settling || !pvv.lipsync_due.is_empty() || !pvv.lipsync_inflight.is_empty()
    }

    // ===== 見に行く用を作る ==========================

    /// 曲の編集を子プロセスへ流した後に呼ぶ。編集が [`QUIET_BEFORE_LIPSYNC`] 止まったら、全部の出力先を見に行く
    /// ([`Self::settle_lipsync`])。続けて編集すると世代が進み、最後の 1 回だけになる。
    pub(crate) fn mark_lipsync_dirty(&mut self) {
        self.forget_unbound_lipsync();
        if lipsync_targets(self.cur.song_doc.song()).is_empty() {
            return;
        }
        let pvv = &mut self.cur.pvv;
        pvv.lipsync_gen = pvv.lipsync_gen.wrapping_add(1);
        pvv.lipsync_settling = true;
        let generation = pvv.lipsync_gen;
        let proxy = self.ipc.event_proxy.clone();
        // **仕掛けたタブ** へ返す (track id は Song スコープの名前)。
        let project = self.pk();
        std::thread::spawn(move || {
            std::thread::sleep(QUIET_BEFORE_LIPSYNC);
            proxy.send(AppEvent::LipsyncDebounceFired { project, generation });
        });
    }

    /// `AppEvent::LipsyncDebounceFired` handler。`generation` の後にまた編集があったなら、次の発火に任せる。
    pub(crate) fn settle_lipsync(&mut self, generation: u64) {
        if generation != self.cur.pvv.lipsync_gen {
            return;
        }
        self.cur.pvv.lipsync_settling = false;
        self.cur.pvv.lipsync_due = lipsync_targets(self.cur.song_doc.song());
        // 入力が変わった発注は、声の合成を待つ間も残さない (背景の thread は残りを聞かずに抜け、エンジンを歌に譲る)。
        let orders: Vec<(u32, u64)> = self.cur.pvv.lipsync_inflight.iter().map(|(t, o)| (*t, **o)).collect();
        for (target, order) in orders {
            if self.lipsync_order(target).fingerprint != order {
                self.cur.pvv.lipsync_inflight.remove(&target);
            }
        }
    }

    /// device の声を描き終えた (`all_sung` = 断られた所が無い)。声が届かずに聞けなかった口があれば、これで聞ける。声を
    /// 待たずに別の音素で作った口と発注は、声のもので作り直す。
    pub(super) fn lipsync_voice_ready(&mut self, device_id: u64, all_sung: bool) {
        let tracks = &self.cur.song_doc.song().tracks;
        let voice = tracks.iter().find(|t| self.voicevox_plugin_id_for_track(t) == Some(device_id));
        let Some(target) = voice.and_then(|t| t.lipsync_target_track) else { return };
        let pvv = &mut self.cur.pvv;
        pvv.lipsync_due.insert(target);
        pvv.lipsync_inflight.remove(&target);
        if all_sung && pvv.lipsync_guessed.remove(&target) {
            pvv.lipsync_fingerprints.remove(&target);
        }
    }

    // ===== 見に行く ==========================

    /// 見に行く用のある出力先の口を、行けるようになったら作り直す。`handle_event` の一番外側の終わりから呼ぶ唯一の口。
    ///
    /// 待つのは、曲に書けない間 (書き出し / 焼き込み) と、声がまだそろわない間 (plugin の読み込み中 / 合成中 / 録り終えるまで
    /// 合成を待たせている間)。先に
    /// 聞くと、1 本ずつしか計算しないエンジンが同じ計算を 2 回して、そのぶん歌が遅れる。
    pub(crate) fn resume_lipsync(&mut self) {
        let pvv = &self.cur.pvv;
        if pvv.lipsync_settling
            || pvv.lipsync_due.is_empty()
            || self.offline_render_busy()
            || self.plugin_loads_pending()
            || self.cur.recording.holds_singing
        {
            return;
        }
        self.forget_unbound_lipsync();
        let due = self.cur.pvv.lipsync_due.clone();
        for target in due.into_iter().filter(|t| !self.lipsync_voice_synthesizing(*t)).collect::<Vec<_>>() {
            self.cur.pvv.lipsync_due.remove(&target);
            self.refresh_lipsync(target);
        }
    }

    /// 口 track `target_id` の声が、まだ合成中か。エンジンにつながらないと分かっている声は待たない (いつ済むか
    /// 分からない。口の画像の割り当てなどは、手元の音素だけで作り直せる)。
    fn lipsync_voice_synthesizing(&self, target_id: u32) -> bool {
        let (song, now) = (self.cur.song_doc.song(), Instant::now());
        song.tracks.iter().filter(|t| is_lipsync_source(song, t, target_id)).any(|t| {
            self.voicevox_synth_status_for_track(t).is_some_and(|s| s.progress.busy && !is_unreachable(s, now))
        })
    }

    /// 口 track `target_id` の口が、いまの入力から作ったものでなければ作り直す。
    fn refresh_lipsync(&mut self, target_id: u32) {
        let LipsyncOrder { fingerprint, queries } = self.lipsync_order(target_id);
        let pvv = &mut self.cur.pvv;
        if pvv.lipsync_fingerprints.get(&target_id) == Some(&fingerprint) {
            // 待っている発注があっても、入力が元へ戻ったので要らない。
            pvv.lipsync_inflight.remove(&target_id);
            return;
        }
        if pvv.lipsync_inflight.get(&target_id).is_some_and(|order| **order == fingerprint) {
            return;
        }
        pvv.lipsync_inflight.remove(&target_id);
        let mouth_map = self.cur.song_doc.song().track_by_id(target_id).and_then(|t| t.mouth_map.as_ref());
        if !mouth_map.is_some_and(MouthMap::is_configured) {
            // 口の画像が 1 つも無い。割り当てたら入力が変わるので、また来る。
            self.cur.pvv.lipsync_fingerprints.insert(target_id, fingerprint);
            return;
        }
        if queries.is_empty() {
            // r.md #18 / #87: 声が無くても、立ち絵が映っている間は閉じ口を置く (歌を最後の 1 つまで消したときの掃除も兼ねる)。
            self.place_lipsync(target_id, fingerprint, Vec::new(), false);
            return;
        }
        self.ensure_voicevox_engine();
        // クリップ上のスピナーと「口パク生成中」の表示は、これが在る間だけ出る。結果の event が必ず外す。
        let order = Arc::new(fingerprint);
        let ticket = LipsyncTicket::of(&order);
        self.cur.pvv.lipsync_inflight.insert(target_id, order);
        let proxy = self.ipc.event_proxy.clone();
        // 結果は **発注したタブ** へ返す (track id は Song スコープの名前なので、住所が無いと別タブの同 id の口 track を
        // 作り直してしまう)。
        let project = self.pk();
        std::thread::spawn(move || {
            let (clips, guessed) = gather_phonemes(queries, || ticket.wanted()).unzip();
            let guessed = guessed.unwrap_or_default();
            proxy.send(AppEvent::LipsyncGenerated { project, target_track_id: target_id, order: ticket, clips, guessed });
        });
    }

    /// `AppEvent::LipsyncGenerated` handler。使うのは **いま待っている発注の結果だけ** — 発注し直した / 曲を差し替えた後に
    /// 届いた結果を置くと、古い口や別の曲の口になる。
    pub(crate) fn receive_lipsync(
        &mut self,
        target_id: u32,
        ticket: &LipsyncTicket,
        clips: Option<Vec<LipsyncClipResult>>,
        guessed: bool,
    ) {
        let pvv = &mut self.cur.pvv;
        let Some(order) = pvv.lipsync_inflight.get(&target_id).filter(|order| LipsyncTicket::of(order) == *ticket) else {
            return;
        };
        let fingerprint = **order;
        pvv.lipsync_inflight.remove(&target_id);
        // 聞けない声があったら、いまの口を残す (聞けた分だけ置くと、残りの声で口が閉じる)。次に編集したときか、声の合成が
        // 済んだときに聞き直す。
        let Some(clips) = clips else { return };
        // 待つ間に書き出しが始まって曲に書けないか、入力が変わっていたら置かない。書けるようになったら作り直す (音素は
        // もう手元にある)。
        if self.offline_render_busy() || self.lipsync_order(target_id).fingerprint != fingerprint {
            self.cur.pvv.lipsync_due.insert(target_id);
            return;
        }
        self.place_lipsync(target_id, fingerprint, clips, guessed);
    }

    /// 集めた音素で口を作り直す。派生データなので undo 履歴に入れない (手編集は保持しない = Q8)。同じ口になるなら曲に
    /// 触らない (作り直すたびに '*' が付かない)。
    fn place_lipsync(&mut self, target_id: u32, fingerprint: u64, clips: Vec<LipsyncClipResult>, guessed: bool) {
        if self.normalize_song_checked(|song| place_mouths(song, target_id, clips)).is_none() {
            return;
        }
        let pvv = &mut self.cur.pvv;
        pvv.lipsync_fingerprints.insert(target_id, fingerprint);
        if guessed {
            pvv.lipsync_guessed.insert(target_id);
        } else {
            pvv.lipsync_guessed.remove(&target_id);
        }
    }

    /// 口 track `target_id` の口が、いまの入力から作ったものか。
    fn lipsync_is_current(&self, target_id: u32) -> bool {
        self.cur.pvv.lipsync_fingerprints.get(&target_id) == Some(&self.lipsync_order(target_id).fingerprint)
    }

    /// 描いた動画の完了の文言に足す、口が声と合っていないことの知らせ。無ければ空。
    pub(crate) fn stale_mouth_note(&self) -> &'static str {
        let mut targets = lipsync_targets(self.cur.song_doc.song()).into_iter();
        if targets.all(|t| self.lipsync_is_current(t)) { "" } else { " (口パクを作り直せていない箇所があります)" }
    }

    // ===== 記録の後始末 ==========================

    /// 出力先でなくなった口 track の、記録と発注を忘れる。
    fn forget_unbound_lipsync(&mut self) {
        let targets = lipsync_targets(self.cur.song_doc.song());
        let pvv = &mut self.cur.pvv;
        pvv.lipsync_fingerprints.retain(|t, _| targets.contains(t));
        pvv.lipsync_guessed.retain(|t| targets.contains(t));
        pvv.lipsync_inflight.retain(|t, _| targets.contains(t));
        pvv.lipsync_due.retain(|t| targets.contains(t));
    }

    /// 履歴を動かす直前に呼ぶ。口は曲と一緒に戻るので、動かした先の口が違う出力先は、何から作った口か分からなくなる。
    /// 記録を消して作り直させる (残すと、直す前の口が「最新」に見える)。
    pub(crate) fn forget_lipsync_replaced_by(&mut self, jump: HistoryJump) {
        let doc = &self.cur.song_doc;
        let Some(next) = doc.history_target(jump) else { return };
        let same = |id: u32| generated_mouth(doc.song(), id).eq(generated_mouth(next, id));
        self.cur.pvv.lipsync_fingerprints.retain(|id, _| same(*id));
    }

    /// 進行中 (編集待ち / 結果待ち) の作り直しをやめる。曲を差し替えたとき (load / new / recovery) に呼ぶ — 保存されて
    /// いる口は最新なので、開いただけで作り直さない (r.md #9)。前の曲の結果が後から届いても使わない。
    pub(crate) fn cancel_pending_lipsync_regen(&mut self) {
        let pvv = &mut self.cur.pvv;
        pvv.lipsync_gen = pvv.lipsync_gen.wrapping_add(1);
        pvv.lipsync_settling = false;
        pvv.lipsync_due.clear();
        pvv.lipsync_inflight.clear();
    }

    /// 開いた直後に呼ぶ。保存されている口は、いまの入力から作ったものとして記録する (開いた後の、口に関わらない編集で
    /// 作り直さない)。
    pub(crate) fn seed_lipsync_fingerprints(&mut self) {
        let targets = lipsync_targets(self.cur.song_doc.song());
        let seeds = targets.into_iter().map(|t| (t, self.lipsync_order(t).fingerprint)).collect();
        self.cur.pvv.lipsync_fingerprints = seeds;
        self.cur.pvv.lipsync_guessed.clear();
    }

    /// load / recovery 時に呼ぶ (r.md #17/#18): 既存プロジェクトの口 track を「高々 1 本の連続 auto_lipsync clip・隙間は
    /// 閉じ口」 という現行の不変条件へ**決定論的に畳み直す** (既存 image event を並べ直すだけで、エンジンには聞かない)。
    /// 旧バージョンで生成した重なり合う複数 auto clip (#17) や、隙間で口が消える clip (#18) がここで正規化される。既に
    /// 目標形なら `rebuild_mouth_clip` が no-op を返し `normalize_song_checked` が epoch を進めないので、正しく保存済みの
    /// プロジェクトを開いても '*' は付かない (r.md #9 の contract を守る)。
    pub(crate) fn normalize_lipsync_clips_on_load(&mut self) {
        for mouth_id in lipsync_targets(self.cur.song_doc.song()) {
            self.normalize_song_checked(|song| {
                // 開き口が無くても、 既存 auto clip があれば rebuild を通して閉じ口だけの
                // 単一 clip へ畳む (旧 clip が全部閉じ口だった場合も 1 本に正規化)。
                let has_auto = |t: &Track| t.clips.iter().any(|c| c.auto_lipsync);
                if !song.track_by_id(mouth_id).is_some_and(has_auto) {
                    return false;
                }
                let spans = shown_open_mouths(song, mouth_id);
                rebuild_mouth_clip(song, mouth_id, spans)
            });
        }
    }

    /// 割れた口の clip を、見えている口のままつなぐ。時間を動かす操作 (セクションの移動など) は口も境目で割るが、口を決める
    /// 入力が変わらなければ作り直しは来ない。曲を子プロセスへ流す前に呼ぶ。
    pub(crate) fn join_split_mouths(&mut self) {
        let song = self.cur.song_doc.song();
        let groups = |id| split_mouths(song, id).into_iter().map(move |clips| (id, clips));
        let split: Vec<_> = lipsync_targets(song).into_iter().flat_map(groups).collect();
        for (mouth_id, clips) in split {
            self.normalize_song_checked(|song| {
                let spans = shown_open_mouths(song, mouth_id);
                join_mouths(song, mouth_id, &clips, &spans)
            });
        }
    }

    /// load 時に [`Self::seed_lipsync_fingerprints`] の後で呼ぶ (r.md #39): 保存されている口が古い世代
    /// ([`common::lipsync::PLACEMENT_GEN`]) なら、一度だけ作り直させる。作り方を変えても入力は変わらないので、これが
    /// 無いと「直したのに変わらない」。聞けなければ口も世代もそのまま残り、次に開いたときにまた試す。
    ///
    /// 開いただけで '*' が付くのは、古い世代の口があるときだけ (r.md #9)。
    pub(crate) fn regenerate_outdated_lipsync_on_load(&mut self) {
        let song = self.cur.song_doc.song();
        let outdated = |id: &u32| song.track_by_id(*id).is_some_and(has_outdated_lipsync);
        let outdated: Vec<u32> = lipsync_targets(song).into_iter().filter(outdated).collect();
        if outdated.is_empty() {
            return;
        }
        tracing::info!(?outdated, "口パクの作り方が新しくなったので作り直す");
        for target in outdated {
            self.cur.pvv.lipsync_fingerprints.remove(&target);
        }
        self.mark_lipsync_dirty();
    }

    /// 保存する曲。まだいまの入力から作り直せていない口には、古い世代の印を付ける — 印が無いと、次に開いたときに最新と
    /// みなされ、声と合わない口が残る。
    pub(crate) fn song_to_save(&self) -> Song {
        let mut song = self.cur.song_doc.song().clone();
        for target in lipsync_targets(&song) {
            if self.lipsync_is_current(target) {
                continue;
            }
            let clips = song.track_by_id_mut(target).into_iter().flat_map(Track::all_clips_mut);
            clips.filter(|c| c.auto_lipsync).for_each(|c| c.lipsync_gen = 0);
        }
        song
    }

    /// **入力を失った口パクの生成物** (`auto_lipsync` の clip / セル) と、
    /// **実在しない口 track を指す binding** を掃除する。戻り値 = 掃除したか。
    ///
    /// 生成物の存在条件は「その口 track を出力先にするソーストラックが在ること」
    /// 1 つ。ソースがゼロになった口 track の生成物は**誰も作り直さない** —
    /// [`Self::mark_lipsync_dirty`] は binding を持つ track が 1 つも無ければ
    /// 何もしないので、再生成の経路に落ちてこない。残ると **歌が無いのに口だけ
    /// 動く** (アレンジの clip でも列のセルでも同じ)。
    ///
    /// **どの経路が孤児を作ったかを数え上げない。** 「入力の無い生成物は在っては
    /// いけない」という規則 1 本で終端させる — producer 側 (トラック削除 /
    /// binding 解除 / トラックの貼り付け…) に散らすと必ず 1 つ漏れる
    /// ([`feedback_sibling_occurrence_check`])。呼ぶのは**ソースが消え得る編集の
    /// 直後**だけで、load 時には呼ばない (開いただけで `*` を立てない、r.md #9)。
    ///
    /// 「閉じ口だけ残す」(= 空の入力で作り直す) ではなく**消す**のは、binding が
    /// どこにも無くなった状態は *一度も bind していない状態* と同じだから。口の
    /// 画像は auto clip だけが置くので、bind していない立ち絵にはそもそも口の層が
    /// 無い。ここで閉じ口を残すと、以後**誰も追従させない**置き土産になる
    /// (body を動かしても付いてこない = r.md #9 の「静かに食い違う」側)。
    ///
    /// 派生データの後始末なので undo step は積まない (`normalize_song_checked`)。
    /// 消した生成物を主導権が指していた行は `normalize_session` が停止へ落とす。
    pub(crate) fn reap_orphan_lipsync(&mut self) -> bool {
        let reaped = self.normalize_song_checked(|song| {
            let live: Vec<u32> = song.tracks.iter().map(|t| t.id).collect();
            let mut changed = false;
            // (a) 消えた口 track を指す binding。残すと編集のたびに口パク再生成の
            //     debounce (400ms の thread) が空回りし続ける。
            for t in &mut song.tracks {
                if t.lipsync_target_track.is_some_and(|id| !live.contains(&id)) {
                    t.lipsync_target_track = None;
                    changed = true;
                }
            }
            // (b) ソースを 1 つも持たない口 track の生成物。
            let sourced = lipsync_targets(song);
            let mut cells_removed = false;
            for t in &mut song.tracks {
                if sourced.contains(&t.id) {
                    continue;
                }
                let before = (t.clips.len(), t.session_clips.len());
                t.clips.retain(|c| !c.auto_lipsync);
                t.session_clips.retain(|c| !c.clip.auto_lipsync);
                cells_removed |= t.session_clips.len() != before.1;
                changed |= (t.clips.len(), t.session_clips.len()) != before;
            }
            if cells_removed {
                song.normalize_session();
            }
            if changed {
                song.gc_clip_contents();
            }
            changed
        }) == Some(true);
        self.forget_unbound_lipsync();
        reaped
    }

    // ===== 出力先と口の画像の割り当て ==========================

    /// `SetLipsyncTarget` handler。声のトラックの出力先を変え、口を作り直させる (binding の変更は undo できる)。
    pub(crate) fn set_lipsync_target(&mut self, track_id: u32, target: Option<u32>) {
        let changed = self.edit_song_checked(|song| {
            song.track_by_id_mut(track_id)
                .is_some_and(|t| std::mem::replace(&mut t.lipsync_target_track, target) != target)
        });
        if !changed {
            return;
        }
        // r.md #17 (retarget leak): 出力先を変更/解除したら、入力を失った旧口 track の
        // 生成物を掃除する (他の vocal がまだ旧 track を出力先にしていれば温存)。
        // 判断は [`Self::reap_orphan_lipsync`] 1 本 (旧出力先を控えて数えない)。
        self.reap_orphan_lipsync();
        self.cur.pvv.lipsync_due.extend(target);
    }

    /// `SetMouthMapSlot` handler。口 track の `mouth_map` の 1 slot を変え、口を作り直させる。
    pub(crate) fn set_mouth_map_slot(&mut self, track_id: u32, shape: MouthShape, source_id: ImageSourceId) {
        let changed = self.edit_song_checked(|song| {
            let Some(t) = song.track_by_id_mut(track_id) else {
                return false;
            };
            let map = t.mouth_map.get_or_insert_with(MouthMap::default);
            let slot = match shape {
                MouthShape::A => &mut map.a,
                MouthShape::I => &mut map.i,
                MouthShape::U => &mut map.u,
                MouthShape::E => &mut map.e,
                MouthShape::O => &mut map.o,
                MouthShape::N => &mut map.n,
                MouthShape::Closed => &mut map.closed,
            };
            std::mem::replace(slot, source_id) != source_id
        });
        if changed {
            self.cur.pvv.lipsync_due.insert(track_id);
        }
    }
}

#[cfg(test)]
mod tests;
