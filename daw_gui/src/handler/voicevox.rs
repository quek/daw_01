//! handler::voicevox — VOICEVOX 歌唱/トーク status + vocal metadata
//!
//! 口パクは [`lipsync`] (発注と受け取り) と [`mouth_rebuild`] (曲を目標形へ畳む純関数群)。
use crate::state::*;
use crate::app_types::*;
use common::lyric_text::Sung;
use common::model::{Clip, ClipContent, ContentId};
use common::plugin_format::PluginFormat;
use common::protocol::{PluginCommand, VocalSynthFailure};
use common::transpose::TrackTranspose;
use std::collections::HashMap;
use std::time::Instant;

pub(crate) mod lipsync;
mod mouth_rebuild;

/// `clip` のノート `note` を **歌う音程** (r.md #157 のコード追従 → r.md #130 の移調、範囲外で歌わないなら `None`)。
///
/// 歌唱のメタデータ ([`collect_sing_metadata`]) がここを通す。口パクも同じメタデータから組む (合成と口の形で別の音程を
/// 使わない)。
/// `in_song` = アレンジのクリップ (ノート開始の曲の拍で移調量とコードを解く)。ランチャーのセルは曲の位置を持たないので
/// 曲の基準値の移調だけ (`TrackTranspose::key`)。
/// 範囲外を 0 に丸めない — 0 は VOICEVOX で休符と衝突する。
fn sung_pitch(transpose: &TrackTranspose<'_>, clip: &Clip, in_song: bool, note: &common::model::Note) -> Option<u8> {
    transpose.key(clip, note, in_song.then(|| clip.content_to_song_beat(note.start_beat)))
}

/// r.md #87: ランチャーのセル用の仮想区間どうし (およびアレンジとの間) に空ける隙間 (秒)。
///
/// フレーズ分割 (`common::voicevox_phrase::split_into_phrases`) は note の隙間で必ず
/// 切れ、フレーズの音は前後に `PHRASE_PAD_FRAMES` (= 47 frame ≒ 0.5 秒) までしか
/// はみ出さない (`phrase_window`)。2 秒あればセル同士・セルとアレンジのフレーズが
/// 混ざらない (歌の先頭 rest `REST_FRAMES` ≒ 0.107 秒も含めて余裕がある)。
const CELL_REGION_GAP_SECS: f64 = 2.0;

/// この track の「合成対象クリップ」と、それを合成タイムラインへ置く**区間の原点** (拍)。並びはアレンジ → セル。
///
/// - アレンジのクリップ (`Track::clips`) は原点 `0.0` = song 拍そのまま。
/// - ランチャーのセル (`Track::session_clips`) は song 絶対位置を持たない
///   (`clip.start_beat` は常に 0) ので、**アレンジの終端より後ろ**へセルごとの
///   専用区間を確保し、その先頭を原点にする。ここを 0 のままにすると、撃って
///   いないセルの歌声が曲頭から鳴る (= 無音を幻の歌声に置き換えるだけ)。
///
/// 配置は `clip.id` 昇順の決定論。フレーズ WAV のキャッシュキーは平行移動不変
/// (`voicevox_render` の「単体 query は平行移動不変」) なので、アレンジを伸ばして
/// 区間がずれても再合成は起きない (mix し直すだけ)。
fn synth_clips_with_base<'a>(
    song: &common::model::Song,
    track: &'a common::model::Track,
    bpm: f32,
) -> Vec<(&'a Clip, f64)> {
    let bpm = bpm.max(0.001);
    let gap = CELL_REGION_GAP_SECS * f64::from(bpm) / 60.0;
    let mut out: Vec<(&Clip, f64)> = track.clips.iter().map(|c| (c, 0.0)).collect();
    if track.session_clips.is_empty() {
        return out;
    }
    // アレンジが占める拍の終端 (クリップが 1 つも無ければ曲頭)。
    let arrangement_end = track
        .clips
        .iter()
        .map(|c| arrangement_synth_end_beat(song, c, bpm))
        .fold(0.0_f64, f64::max);
    let mut cells: Vec<&common::model::SessionClip> = track.session_clips.iter().collect();
    cells.sort_by_key(|s| s.clip.id);
    let mut cursor = arrangement_end + gap;
    for s in cells {
        out.push((&s.clip, cursor));
        cursor += s.clip.length_beats.max(0.0) + gap;
    }
    out
}

/// 読み上げ (talk) の WAV 長は **合成してみるまで分からない** (テキスト → 秒の
/// 予測式を持たない) ので、Text クリップを持つトラックではセル区間をこの秒数ぶん
/// 余分に後ろへずらす。字幕は 1 行なので、これを超える発話は
/// 現実的に無い。足りなかった場合も builtin 側が区間の境界で書き込みを打ち切るので
/// **セルの音に混ざることはない** (末尾が切れるだけ)。
const TALK_TAIL_ALLOWANCE_SECS: f64 = 60.0;

/// アレンジのクリップ 1 つが合成タイムラインで占める終端の拍。
///
/// **クリップの窓だけでは足りない** — 読み上げ ([`collect_talk_metadata`]) は WAV が窓の末尾を越えて
/// 鳴り続けるので、窓の終端で測るとセルの仮想区間がアレンジの尻尾に食い込む (= セルの声に前の読み上げが
/// 混ざる)。実際に置かれる拍で測る (歌唱は窓の末尾で切るので窓の終端に収まる)。
fn arrangement_synth_end_beat(song: &common::model::Song, clip: &Clip, bpm: f32) -> f64 {
    let end = clip.start_beat + clip.length_beats;
    let allowance = TALK_TAIL_ALLOWANCE_SECS * f64::from(bpm) / 60.0;
    if clip_reading(song, clip).is_some() { end.max(clip.start_beat + allowance) } else { end }
}

/// この clip が **読み上げる** 字幕 ([`Clip::reading`]、sequencer の読み上げトリガと同じ条件)。
fn clip_reading<'a>(song: &'a common::model::Song, clip: &Clip) -> Option<&'a common::model::TextContent> {
    clip.reading(song.clip_contents.get(&clip.content_id)?)
}

/// 1 clip の notes を builtin VOICEVOX 向けの [`NoteMetadata`] へ変換する。
///
/// `note_id` は **安定 id** (アーキ不変条件 1): `(clip.id, note.id)` から
/// [`common::plugin_metadata::sing_note_id`] で決定論的に導出する。daw_audio の
/// sequencer が **同じ関数**で note-on の既定 id を作るので、「クリップ先頭に 1 音足すと
/// 以降の全 note_id がずれる」が起きない (同時に鳴る音と重なるときの扱いは `sing_note_id`)。
///
/// `start_beat` は content-local → song-absolute (r.md #44: note は content 原点基準)、
/// さらに `base_beat` (= [`synth_clips_with_base`] が割り当てた区間の原点) を足す。
/// アレンジのクリップは `base_beat == 0.0` なので従来と同じ値になる。
/// `clip_id` は `note_id` の導出元であり、合成進捗のクリップ帰属にも使う (r.md #75)。
/// `speaker_id` は per-clip 歌唱声 (`0` = builtin 側で `DEFAULT_SINGER_ID` へフォールバック)。
///
/// r.md #130: `pitch` は **歌う音程** ([`sung_pitch`]、移調込み)。範囲外で歌わないノートは載せない
/// (sequencer も同じノートを鳴らさない)。VOICEVOX のキャッシュキーは音程を
/// 含むので、移調すると再合成され、元に戻せばキャッシュに当たる。
///
/// 載せるのは **この clip が歌う** note だけ — 始まりが窓の中、長さは窓の末尾まで
/// ([`Clip::sounding_note_len`]、sequencer が note を鳴らす姿と同じ)。 歌う字は本文から求めたもの (`sung`) で、読みの分からない
/// 漢字から先は載せない。 合成した歌は clip の窓で切られずに
/// 流れるので、窓の外を載せると、分割の片 (同じ content を別の窓で見る) を動かしたときに隠れている
/// 前後の片まで動かした先で歌う。
fn collect_sing_metadata(
    song: &common::model::Song,
    sung: &HashMap<u32, Sung<'_>>,
    clip: &Clip,
    base_beat: f64,
    transpose: &TrackTranspose<'_>,
) -> Vec<common::plugin_metadata::NoteMetadata> {
    // 区間の原点が 0 なのはアレンジのクリップだけ ([`synth_clips_with_base`])。
    let in_song = base_beat == 0.0;
    let Some(common::model::ClipContent::Midi(content)) = song.clip_contents.get(&clip.content_id) else { return Vec::new() };
    let played = common::model::played_spans(&content.notes);
    content
        .notes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let written = (n.start_beat, clip.sounding_note_len(n)?);
            let shifted = |&p| clip.played_span(n, p).map(|(start, end)| (start, end - start));
            let (start, duration_beats) = played.get(i).map_or(Some(written), shifted)?;
            let lyric = match sung.get(&n.id)? {
                Sung::Kana(kana) => (*kana).to_string(),
                Sung::NoLyric => String::new(),
                Sung::Waiting => return None,
            };
            Some(common::plugin_metadata::NoteMetadata {
                note_id: common::plugin_metadata::sing_note_id(clip.id, n.id),
                start_beat: base_beat + clip.content_to_song_beat(start),
                duration_beats,
                pitch: sung_pitch(transpose, clip, in_song, n)?,
                velocity: n.played_velocity(),
                lyric,
                clip_id: clip.id,
                speaker_id: clip.speaker_id,
                cell_base_beat: base_beat,
            })
        })
        .collect()
}

/// `clips` ([`synth_clips_with_base`]) が歌う note 全部。合成に渡すものと、口パクの音素を調べるもの。
fn sung_notes(
    song: &common::model::Song,
    clips: &[(&Clip, f64)],
    transpose: &TrackTranspose<'_>,
) -> Vec<common::plugin_metadata::NoteMetadata> {
    // 割った片は何十個でも同じ中身を見るので、歌詞の対応は中身ごとに 1 回だけ求める。
    let mut aligned: HashMap<ContentId, common::lyric_text::Alignment> = HashMap::new();
    for (clip, _) in clips {
        if let Some(ClipContent::Midi(c)) = song.clip_contents.get(&clip.content_id) {
            aligned.entry(clip.content_id).or_insert_with(|| common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes));
        }
    }
    let sung: HashMap<ContentId, HashMap<u32, Sung<'_>>> = aligned.iter().map(|(&id, al)| (id, al.sung())).collect();
    let sing = |&(clip, base): &(&Clip, f64)| {
        sung.get(&clip.content_id).map(|sung| collect_sing_metadata(song, sung, clip, base, transpose)).unwrap_or_default()
    };
    clips.iter().flat_map(sing).collect()
}

/// `clip` を読み上げる声 (`/speakers` のスタイル)。合成・口パク・声の欄は、どれもこれを通す。
///
/// 番号 0 は「四国めたん あまあま」という実在の声でもあるので、選んだとき一緒に焼き込む名前があるかで見分ける。名前が
/// 無ければ、まだ選んでいない = 既定の声。
pub(crate) fn talk_speaker(clip: &Clip) -> u32 {
    if clip.speaker_id == 0 && clip.singer_name.is_empty() {
        common::voicevox::DEFAULT_TALK_SPEAKER_ID
    } else {
        clip.speaker_id
    }
}

/// (talk) 1 clip の `ClipContent::Text` を [`TalkMetadata`] へ変換する (`docs/plan_voicevox_talk.md` §3.2)。
///
/// **読み上げない字幕 (空テキスト / 分割の続きの片) は両側で skip** する ([`Clip::reading`]) — 1 つの文は
/// 最初の片が 1 回だけ読み、読み上げの WAV は片の終わりで切られずに最後まで鳴る。声は per-clip
/// ([`talk_speaker`])、スケールは `clip.talk`。`clip_id` は合成進捗のクリップ帰属 (r.md #75) — これが無いと Text
/// クリップにスピナーが一切点かない。
fn collect_talk_metadata(
    song: &common::model::Song,
    clip: &Clip,
    base_beat: f64,
) -> Option<common::plugin_metadata::TalkMetadata> {
    let text = clip_reading(song, clip)?;
    let scales = clip.talk.unwrap_or_default();
    Some(common::plugin_metadata::TalkMetadata {
        start_beat: base_beat + clip.start_beat,
        text: text.text.clone(),
        speaker_id: talk_speaker(clip),
        speed_scale: scales.speed_scale,
        pitch_scale: scales.pitch_scale,
        intonation_scale: scales.intonation_scale,
        volume_scale: scales.volume_scale,
        clip_id: clip.id,
        cell_base_beat: base_beat,
    })
}

/// エンジンにつながらないと見なすか (合成が、届かないまま [`VOICEVOX_ENGINE_WARNING`] 以上続いている)。エンジンの起動に
/// 数秒かかるので、その間は「合成中」に見せる。
fn is_unreachable(status: &VocalSynthStatus, now: Instant) -> bool {
    status.progress.busy
        && status.failing_since.is_some_and(|t| now.duration_since(t) >= VOICEVOX_ENGINE_WARNING)
}

impl AppData {
    // ===== VOICEVOX 生成状態の可視化 ==========================

    /// `VoicevoxSynthStatus` IPC handler。per-plugin の busy + 失敗種別 + 進捗を更新する。
    /// `Unreachable` の立上りで `failing_since` を記録 (継続中は維持) して 5s 後に
    /// 「engine 未接続」へ、`Rejected` は `rejected` に理由を積んで即時「合成できない箇所」
    /// 表示へ。成功 (`None`) で両方クリア。idle かつ失敗なしの entry は掃除して
    /// `voicevox_any_generating` 等の判定を軽く保つ (= 進捗もクリアされる)。
    pub(crate) fn apply_voicevox_synth_status(
        &mut self,
        device_id: u64,
        progress: common::protocol::VocalSynthProgress,
    ) {
        let now = Instant::now();
        let failure = progress.failure.clone();
        let entry = self
            .cur.pvv
            .voicevox_synth_status
            .entry(device_id)
            .or_default();
        let was_busy = entry.progress.busy;
        let recovered = entry.failing_since.is_some() || (was_busy && !progress.busy);
        if recovered && failure != VocalSynthFailure::Unreachable {
            self.voicevox.lyric_engine_silent = false;
        }
        entry.progress = progress;
        match failure {
            VocalSynthFailure::None => {
                entry.failing_since = None;
                entry.rejected = None;
            }
            VocalSynthFailure::Unreachable => {
                entry.failing_since.get_or_insert(now);
                entry.rejected = None;
            }
            VocalSynthFailure::Rejected { detail } => {
                entry.failing_since = None;
                entry.rejected = Some(detail);
            }
        }
        let finished = was_busy && !entry.progress.busy;
        let all_sung = entry.rejected.is_none();
        if !entry.progress.busy && entry.failing_since.is_none() && all_sung {
            self.cur.pvv.voicevox_synth_status.remove(&device_id);
        }
        if finished {
            self.lipsync_voice_ready(device_id, all_sung);
        }
    }

    /// engine には到達できているのに合成できなかった理由 (歌詞が不正 / engine の失敗。あれば最初の 1 件)。
    /// overlay が「合成できない箇所があります」表示に使う。
    pub fn voicevox_rejected_detail(&self) -> Option<&str> {
        self.cur.pvv
            .voicevox_synth_status
            .values()
            .find_map(|s| s.rejected.as_deref())
    }

    /// track が持つ builtin VOICEVOX device の安定 device id (= load 済なら)。
    /// `sync_vocal_metadata` の lookup と同じ (device 実在 → `loaded_devices` で
    /// load 確認)。
    pub fn voicevox_plugin_id_for_track(&self, track: &common::model::Track) -> Option<u64> {
        track
            .plugins()
            .find(|d| {
                d.format == PluginFormat::Builtin
                    && d.plugin_id == common::plugin_db::BUILTIN_ID_VOICEVOX
            })
            .map(|d| d.id)
            .filter(|id| self.cur.pipc.loaded_devices.contains_key(id))
    }

    /// 鍵盤プレビュー (鍵盤レーンの click / ノート移動の試聴 / MIDI 入力のモニター) が鳴らす `key` の 1 音を、
    /// トラックの builtin VOICEVOX に用意させる。VOICEVOX を持たないトラックでは何もしない。
    ///
    /// 発音そのものは `AudioCommand::PreviewNoteOn` が運ぶ (呼び出し側 = `send_preview_key_on`)。こちらを
    /// 先に送るが、経路が別なので順序は保証されない — device は「押されている間に届いたら鳴らす」。
    pub(crate) fn prepare_vocal_key_preview(&self, track_id: u32, key: u8, singer: Option<u32>) {
        let Some(track) = self.cur.song_doc.song().track_by_id(track_id) else {
            return;
        };
        let Some(device_id) = self.voicevox_plugin_id_for_track(track) else {
            return;
        };
        self.send_plugin(PluginCommand::PrepareVocalKeyPreview {
            device: self.dev(device_id),
            key,
            singer_id: singer.unwrap_or_else(|| self.key_preview_singer_id(track)),
        });
    }

    /// 鍵盤プレビューを歌わせる歌手: このトラックで選んでいる歌うクリップ (ピアノロールで開いているのは
    /// 選択のうち開始が一番早いクリップ) があればその声 (未設定 `0` もそのまま — そのクリップは既定の
    /// 歌手で歌う)。無ければ、ここに新しく作るクリップが引き継ぐ声と同じ ([`inherited_voice`])。
    ///
    /// 見るのは **歌うクリップだけ** ([`clip_sings`])。
    fn key_preview_singer_id(&self, track: &common::model::Track) -> u32 {
        use crate::handler::clips::{clip_sings, inherited_voice};
        let song = self.cur.song_doc.song();
        // 選択は開始拍順。複数トラックにまたがる選択でも、このトラックのぶんを見る。
        let selected = self
            .selected_clip_refs()
            .into_iter()
            .filter(|k| k.track_id == track.id)
            .filter_map(|k| song.clip_by_key(k))
            .find(|c| clip_sings(&song.clip_contents, c));
        match selected {
            Some(clip) => clip.speaker_id,
            None => inherited_voice(track, &song.clip_contents).0,
        }
    }

    /// track の builtin VOICEVOX の合成状態 (`None` = 持っていないか、することが無い)。
    fn voicevox_synth_status_for_track(&self, track: &common::model::Track) -> Option<&VocalSynthStatus> {
        self.cur.pvv.voicevox_synth_status.get(&self.voicevox_plugin_id_for_track(track)?)
    }

    /// track の歌唱/読み上げ WAV 合成が進行中か (= 所属 builtin VOICEVOX が busy)。
    pub fn track_wav_synthesizing(&self, track_id: u32) -> bool {
        let track = self.cur.song_doc.song().track_by_id(track_id);
        track.and_then(|t| self.voicevox_synth_status_for_track(t)).is_some_and(|s| s.progress.busy)
    }

    /// このクリップに **未完了フレーズが掛かっているか** (= クリップ上スピナーの点灯条件)。
    /// 「トラックが busy」ではないので、1 ノート直しただけで同トラックの全クリップが
    /// 回ることがなくなる (r.md #75)。
    pub fn clip_wav_synthesizing(&self, track_id: u32, clip_id: u32) -> bool {
        let track = self.cur.song_doc.song().track_by_id(track_id);
        track
            .and_then(|t| self.voicevox_synth_status_for_track(t))
            .is_some_and(|s| s.progress.pending_clips.binary_search(&clip_id).is_ok())
    }

    /// 曲中の builtin VOICEVOX device の安定 id (load 済のものだけ、track 順)。
    /// 書き出し前の合成完了ゲートが「誰を待つか」を決めるのに使う。
    pub(crate) fn all_vocal_synth_device_ids(&self) -> Vec<u64> {
        self.cur.song_doc
            .song()
            .tracks
            .iter()
            .filter(|t| t.is_voicevox_vocal())
            .filter_map(|t| self.voicevox_plugin_id_for_track(t))
            .collect()
    }

    /// いずれかの VOICEVOX 生成 (WAV 合成 / 口パク) が進行中か。
    pub fn voicevox_any_generating(&self) -> bool {
        !self.cur.pvv.lipsync_inflight.is_empty()
            || self.cur.pvv.voicevox_synth_status.values().any(|s| s.progress.busy)
    }

    /// 合成待ちのフレーズ総数 (= 全体オーバーレイの「残り N フレーズ」)。
    /// r.md #75 で合成の最小単位がフレーズになったので、旧
    /// `voicevox_synth_busy_count` (= busy な track 数) は意味を失った。
    pub fn voicevox_pending_phrase_count(&self) -> u32 {
        self.cur.pvv
            .voicevox_synth_status
            .values()
            .map(|s| s.progress.pending)
            .sum()
    }

    /// `device_id` の歌を描き終えないまま、host が待つのをやめた理由。
    pub(crate) fn unfinished_vocal_reason(&self, device_id: u64) -> &'static str {
        let status = self.cur.pvv.voicevox_synth_status.get(&device_id);
        if status.is_some_and(|s| s.failing_since.is_some()) {
            "VOICEVOX エンジンにつながらず、歌声がそろいません"
        } else {
            "歌声の合成が進みません"
        }
    }

    /// 描いた音の完了の文言に足す、歌えなかった箇所の知らせ (`baked` = 描いたトラックか)。無ければ空。
    pub(crate) fn unsung_note(&self, baked: impl Fn(u32) -> bool) -> String {
        let tracks = self.cur.song_doc.song().tracks.iter().filter(|t| baked(t.id));
        let rejected = tracks.filter_map(|t| self.voicevox_synth_status_for_track(t)?.rejected.as_ref()).next();
        rejected.map_or_else(String::new, |reason| format!(" (歌声を合成できない箇所があります: {reason})"))
    }

    /// r.md #75: 合成の塊の長さ (秒) を設定する。
    ///
    /// ドラッグ中 (`commit = false`) は表示値だけ動かし、確定 (release / 数値入力 /
    /// ダブルクリックリセット) でだけ保存と再合成を行う。**これは合成結果を変える入力**
    /// なので、確定時は差分キャッシュを落として全 device へ流し直す (= 曲全体の再合成)。
    /// 落とさないと再送されず、フレーズ WAV のキャッシュキーに混ぜてある以上
    /// 「設定が効かない」ように見える。
    pub(crate) fn set_voicevox_chunk_secs(&mut self, secs: f32, commit: bool) {
        let next = secs.clamp(
            common::voicevox_phrase::MIN_CHUNK_SECS,
            common::voicevox_phrase::MAX_CHUNK_SECS,
        );
        if (next - self.ui_prefs.voicevox_chunk_secs).abs() >= 1e-3 {
            self.ui_prefs.voicevox_chunk_secs = next;
        }
        if !commit {
            return;
        }
        self.persist_app_config();
        self.cur.pvv.voicevox_metadata_sent.clear();
        self.sync_vocal_metadata();
    }

    /// 別プロジェクトへ切り替えるときに捨てる VOICEVOX の in-flight / 送信記憶。
    ///
    /// device_id は project ごとに再割当されるので、stale entry が誤 hit すると
    /// 新 project の vocal device に seed 合成が飛ばず無音になる。書き出しの
    /// 合成完了ゲートも同様に畳む (前の曲の device を待ち続けない)。
    pub(crate) fn reset_voicevox_sync_state(&mut self) {
        self.cur.pvv.sung_contents.clear();
        self.cur.pvv.voicevox_metadata_sent.clear();
        self.cur.pvv.priority_sent.clear();
        self.cur.pipc.pending_vocal_synth_export.clear();
    }

    /// アプリ設定の「合成の塊の長さ」(秒) を有効範囲へクランプして返す。
    /// SSoT は `app_config.json` の `voicevox_chunk_secs`。
    pub(crate) fn voicevox_chunk_secs(&self) -> f32 {
        self.ui_prefs.voicevox_chunk_secs.clamp(
            common::voicevox_phrase::MIN_CHUNK_SECS,
            common::voicevox_phrase::MAX_CHUNK_SECS,
        )
    }

    /// engine 未接続警告を出すべきか ([`is_unreachable`])。
    pub fn voicevox_engine_unreachable(&self, now: Instant) -> bool {
        self.cur.pvv.voicevox_synth_status.values().any(|s| is_unreachable(s, now))
    }

    /// スピナーを回し続ける (= 連続再描画を要求する) べきか。engine 未接続が
    /// 確定したら static 警告にして再描画を止める (CPU spin させない)。
    pub fn voicevox_animating(&self, now: Instant) -> bool {
        self.voicevox_any_generating() && !self.voicevox_engine_unreachable(now)
    }

    /// PR-V3: track.source = Vocal で instrument に builtin VOICEVOX が
    /// load されている全 track の clip notes を `NoteMetadata` 配列に
    /// 変換し、 plugin host に `SetBuiltinPluginNoteMetadata` で送る。
    /// plugin_id 未確定 (= load 完了通知前) の track はスキップ、
    /// `SlotPluginLoadedFromChild` 受信時に再呼び出しされる。
    ///
    /// PR-V4 follow-up: vocal track が 1 つでも存在するなら VOICEVOX
    /// engine を lazy spawn する。 旧 `begin_vocal_synth` 内にあった
    /// 起動 logic を移植 (= localhost:50021 が起動済でなければ自動で
    /// spawn、 builtin plugin の HTTP synth を成功させる前提)。
    pub fn sync_vocal_metadata(&mut self) {
        let mut sent = false;
        let bpm = self.cur.song_doc.song().bpm;
        // r.md #75: 塊 (= `/sing_frame_audio_query` 1 回) の長さ。アプリ設定が SSoT。
        let chunk_secs = self.voicevox_chunk_secs();
        // r.md #131: 無効なトラックは合成しない — メタデータを送ると plugin host の synth thread が自動起動する
        // (`builtin/voicevox.rs` の `set_note_metadata`)。有効な vocal トラックが無ければ engine も起動しない。
        let has_live_vocal = {
            let song = self.cur.song_doc.song();
            song.tracks.iter().any(|t| t.is_voicevox_vocal() && song.track_effectively_enabled(t.id))
        };
        if has_live_vocal {
            self.ensure_voicevox_engine();
        }
        for track in &self.cur.song_doc.song().tracks {
            if !track.is_voicevox_vocal() || !self.cur.song_doc.song().track_effectively_enabled(track.id) {
                continue;
            }
            // builtin VOICEVOX を chain 内に持つ device の安定 id
            // (`loaded_devices` に居ること = load 完了確認込み)。
            let Some(host_plugin_id) = self.voicevox_plugin_id_for_track(track) else {
                continue;
            };

            let song = self.cur.song_doc.song();
            // 全 clip (アレンジ + ランチャーのセル) の notes / 字幕を metadata
            // 配列へ flatten する (組み立ての規則は下の 3 つの純粋関数が持つ)。
            // **セルを落とすと撃っても無音**、**原点を 0 のまま足すと撃たなくても
            // 曲頭で歌い出す** ので、走査と原点は必ず `synth_clips_with_base` 1 本で
            // 揃える (r.md #87)。
            let clips = synth_clips_with_base(song, track, bpm);
            // r.md #130 / #157: 歌うのは追従・移調込みの音程。ただし **このトラックを焼いている間は書いた音** (Q8:
            // 焼いた音はもう一度移調 / コードに追従するので、焼き込むと二重になる)。焼き終えたら差分キャッシュの比較で
            // 追従・移調込みのメタデータが自動で送り直される。
            let transpose = if self.baking_vocal_track() == Some(track.id) {
                TrackTranspose::written(song)
            } else {
                // 自分の和音は世代キャッシュから (flush のたびに検出し直さない)。
                self.track_transpose(track.id)
            };
            let entries = sung_notes(song, &clips, &transpose);
            let talk: Vec<common::plugin_metadata::TalkMetadata> = clips
                .iter()
                .filter_map(|&(clip, base)| collect_talk_metadata(song, clip, base))
                .collect();
            // r.md #27: この device の歌唱/読み上げ入力 (bpm/notes/talk) が前回送信から
            // 変わっていなければ再送しない (= builtin plugin が不要な再合成を走らせない)。
            // `sync_vocal_metadata` は epoch bump のたびに呼ばれるので、Transform 等の
            // 非 vocal 編集ではここが cache hit → send skip になる。`sync_ara_documents`
            // の差分キャッシュと同 idiom。
            // r.md #75: `chunk_secs` は **合成結果を変える入力**なので比較に含める
            // (含めないと設定つまみを動かしても再送されない)。**playhead はここに
            // 入れない** — 入れるとトランスポートのたびに再合成になる (順序ヒントは
            // 専用の `SetVocalSynthPriority`)。
            if self
                .cur.pvv
                .voicevox_metadata_sent
                .get(&host_plugin_id)
                .is_some_and(|(b, c, e, t)| {
                    *b == bpm && *c == chunk_secs && *e == entries && *t == talk
                })
            {
                continue;
            }
            // 歌詞のあるクリップへ録っている間は、前に合成した歌を鳴らし続け、録り終えたときに 1 回だけ送る
            // (`close_recording_session`)。前に送った控えの無いもの (読み込み直後 / 焼く前の送り直し) は待たせない。
            if self.cur.recording.holds_singing && self.cur.pvv.voicevox_metadata_sent.contains_key(&host_plugin_id) {
                continue;
            }
            self.cur.pvv.voicevox_metadata_sent.insert(
                host_plugin_id,
                (bpm, chunk_secs, entries.clone(), talk.clone()),
            );
            // r.md #87: 順序ヒントは metadata より **先に**送る。合成順序は job を
            // 積んだ瞬間に 1 度だけ決まる (`PhraseRenderer::new` が hint を読む) ので、
            // 「busy になってから送る」経路 (`send_vocal_synth_priority_if_moved`) だけ
            // だと、**その job には前回の位置が効く**。セルに歌詞を書いた最初の 1 回が
            // 一番待たされるのに、そこだけ効かないことになる。同じ channel の FIFO
            // なので、先に送れば host は必ず先に atomic へ書く。
            if let Some(beat) = self.vocal_synth_priority_beat(track, bpm) {
                self.cur.pvv.priority_sent.insert(host_plugin_id, beat);
                self.send_plugin(PluginCommand::SetVocalSynthPriority {
                    device: self.dev(host_plugin_id),
                    playhead_beats: beat,
                });
            }
            self.send_plugin(PluginCommand::SetBuiltinPluginNoteMetadata {
                device: self.dev(host_plugin_id),
                bpm,
                chunk_secs,
                entries,
                talk,
            });
            sent = true;
        }
        if sent {
            // 声が変わるので、口も見直す。間を置くのは、「合成中」の報告が先に届くようにするため (口は合成が済むのを待つ)。
            self.mark_lipsync_dirty();
        }
    }

    /// 合成中の builtin VOICEVOX へ「その行がいま鳴らしている位置」を送る
    /// (r.md #75 / #87)。前回送信から **1 拍以上動いたときだけ**送るので、
    /// トランスポート中でも IPC は数 Hz 以下に収まる。busy な device が 1 つも
    /// 無ければ何もしない。
    ///
    /// **再合成はトリガしない** (`SetVocalSynthPriority` は順序ヒント専用)。停止 / seek でも
    /// 位置が動くので、同じ経路で届く。
    pub(crate) fn send_vocal_synth_priority_if_moved(&mut self) {
        if self.cur.pvv.voicevox_synth_status.is_empty() {
            return;
        }
        let bpm = self.cur.song_doc.song().bpm;
        // 位置は **device (= track) ごと**に違う (行ごとに時間軸の供給元が違うため)。
        // 借用を跨がないよう先に解いてから送る。
        let targets: Vec<(u64, f64)> = self
            .cur.song_doc
            .song()
            .tracks
            .iter()
            .filter_map(|track| {
                let device_id = self.voicevox_plugin_id_for_track(track)?;
                if !self
                    .cur.pvv
                    .voicevox_synth_status
                    .get(&device_id)
                    .is_some_and(|s| s.progress.busy)
                {
                    return None;
                }
                Some((device_id, self.vocal_synth_priority_beat(track, bpm)?))
            })
            .collect();
        for (device_id, beat) in targets {
            let moved = self
                .cur.pvv
                .priority_sent
                .get(&device_id)
                .is_none_or(|prev| (beat - prev).abs() >= 1.0);
            if !moved {
                continue;
            }
            self.cur.pvv.priority_sent.insert(device_id, beat);
            self.send_plugin(PluginCommand::SetVocalSynthPriority {
                device: self.dev(device_id),
                playhead_beats: beat,
            });
        }
    }

    /// この track の合成順序ヒント (`SetVocalSynthPriority`) に載せる
    /// **合成タイムラインの拍** — [`synth_clips_with_base`] と同じ座標系。
    ///
    /// 送るのは「合成タイムライン上の距離」ではなく **ユーザーがいま聴こうとして
    /// いるもの**の位置。ランチャーのセルはアレンジの終端より後ろの仮想区間に
    /// 置かれるので、song の playhead をそのまま送ると距離が常に最大 =
    /// **セルは撃っても最後まで合成されない** (「▶ を押しても当分歌わない」)。
    ///
    /// 判断の SSoT は行の主導権 ([`common::model::RowPlayback`]) —
    /// 「この行がいま何を鳴らす行か」そのものだから:
    ///
    /// 1. 行がセルを鳴らしている (engine 観測、届いていなければ `Song` の起点) →
    ///    **そのセルの位相**。この行のアレンジのクリップはそもそも鳴らないので、
    ///    playhead を送る意味が無い
    /// 2. 行がアレンジのままでも、**この track のセルを選んでいる** → そのセルの先頭
    ///    (= これから撃つ / 歌詞を書いている最中)。 セル選択はアレンジの範囲選択と
    ///    排他 (`drop_cell_selection_if_arrangement`) なので、古い選択が残って
    ///    アレンジ側の合成を後回しにすることは無い
    /// 3. どちらでもない → song の playhead (= 従来どおり。アレンジを普通に作って
    ///    いる間はセルが遠いので自然に後回しになる)
    fn vocal_synth_priority_beat(&self, track: &common::model::Track, bpm: f32) -> Option<f64> {
        let playhead = self.cur.transport.playhead_beat;
        let Some((clip_id, phase)) = self.focused_synth_cell(track) else {
            return playhead;
        };
        let base = synth_clips_with_base(self.cur.song_doc.song(), track, bpm)
            .into_iter()
            .find_map(|(c, base)| (c.id == clip_id).then_some(base));
        match base {
            Some(base) => Some(base + phase),
            None => playhead,
        }
    }

    /// この track で **ユーザーがいま聴こうとしているセル** と、その中の位相
    /// (`None` = アレンジを聴いている)。判断の順は
    /// [`Self::vocal_synth_priority_beat`] の doc。
    fn focused_synth_cell(&self, track: &common::model::Track) -> Option<(u32, f64)> {
        use crate::event_launcher::{LauncherCellKey, LauncherRow};
        let row = LauncherRow::Track(track.id);
        if let Some(clip_id) = self.running_playback(row).playing_clip_id()
            && track.session_clip_by_id(clip_id).is_some()
        {
            // 位相は編集面のプレイヘッドと同じ 1 本で解く (式を写さない)。
            // 走行状態が届いていない (= 撃った起点のまま停止中) なら先頭。
            let phase = self
                .editor_playhead_beat(common::model::ClipKey {
                    track_id: track.id,
                    clip_id,
                })
                .unwrap_or(0.0);
            return Some((clip_id, phase));
        }
        // 面の判定は **セル選択が生きているか** 1 つ (`shown_pianoroll_clips` と同じ
        // 判定)。 last-wins タグは Delete / Cut の宛先を持つ別の関心事で、セルの
        // ピアノロールで歌詞を打つ (= ノートを選ぶ) だけで `Notes` へ倒れるので、
        // これを使うと **歌詞を書いている最中のセルだけが合成の後回し** になる。
        // アレンジの面を選べばセル選択は排他で降りるので、古い選択が残って
        // アレンジ側の合成を後回しにすることも無い。
        let cells = self.live_launcher_cells();
        // 末尾 = 最後に click したセル。
        let clip_id = cells
            .iter()
            .rev()
            .find_map(|c| match c {
                LauncherCellKey::Track(k) if k.track_id == track.id => Some(k.clip_id),
                _ => None,
            })?;
        track
            .session_clip_by_id(clip_id)
            .is_some()
            .then_some((clip_id, 0.0))
    }

}

#[cfg(test)]
mod cell_region_tests {
    //! r.md #87: ランチャーのセルを合成タイムラインへ置く区間の割り当て。
    //!
    //! ここが壊れると**静かに**壊れる — 区間がアレンジと重なれば「撃っていないのに
    //! 曲頭で歌い出す」、セル同士が重なれば「別のセルの声が混ざる」。どちらも
    //! コンパイルもテストも素通りして、実機で耳で気付くしかない種類の欠陥。
    use super::{CELL_REGION_GAP_SECS, synth_clips_with_base};
    use common::model::{Clip, SessionClip, Track};

    fn cell(id: u32, len: f64) -> SessionClip {
        SessionClip {
            scene_id: id,
            clip: Clip { id, start_beat: 0.0, length_beats: len, ..Default::default() },
            launch: common::model::LaunchSettings::default(),
        }
    }

    #[test]
    fn cell_regions_never_overlap_the_arrangement_or_each_other() {
        let bpm = 120.0_f32;
        let gap = CELL_REGION_GAP_SECS * f64::from(bpm) / 60.0;
        let track = Track {
            clips: vec![
                Clip { id: 1, start_beat: 0.0, length_beats: 8.0, ..Default::default() },
                Clip { id: 2, start_beat: 16.0, length_beats: 4.0, ..Default::default() },
            ],
            // わざと id 昇順でない順で持たせる (並び順ではなく id で決まること)。
            session_clips: vec![cell(5, 4.0), cell(3, 2.0)],
            ..Default::default()
        };
        let placed = synth_clips_with_base(&common::model::Song::default(), &track, bpm);
        assert_eq!(placed.len(), 4);
        // アレンジのクリップは原点 0 (= song 拍そのまま)。
        assert!(placed[..2].iter().all(|&(_, base)| base == 0.0));
        // セルは id 昇順で、アレンジ終端 (20 拍) の後ろへ隙間を空けて並ぶ。
        let cells: Vec<(u32, f64)> = placed[2..].iter().map(|&(c, b)| (c.id, b)).collect();
        assert_eq!(cells[0].0, 3);
        assert_eq!(cells[1].0, 5);
        assert!(cells[0].1 >= 20.0 + gap, "セル 3 がアレンジに食い込んでいる: {cells:?}");
        // セル 3 は 2 拍ぶん占めるので、次の原点はそれ + 隙間より後ろ。
        assert!(cells[1].1 >= cells[0].1 + 2.0 + gap, "セル同士が重なっている: {cells:?}");
    }

    /// 左端を外へ伸ばしたクリップの、中身の頭より前のノートも、見えている所で歌い、続くノートと 1 つのフレーズになる。
    /// 口パクも同じノートから作る。
    #[test]
    fn 中身の頭より前のノートも見えている所で歌う() {
        use common::model::{ClipContent, MidiContent, Note, Song};
        let mut song = Song::default();
        let note = |id, start_beat| Note { id, start_beat, duration_beats: 1.0, pitch: 60, ..Note::default() };
        let notes = vec![note(1, -1.0), note(2, 0.0), note(3, -9.0)];
        let content_id = song.alloc_content(ClipContent::Midi(MidiContent { notes, ..MidiContent::default() }), String::new());
        let window = Clip { length_beats: 8.0, content_offset_beats: -4.0, content_id, ..Clip::default() };
        let mut one_bar_cell = cell(2, 8.0);
        one_bar_cell.clip = Clip { id: 2, ..window.clone() };
        let clips = vec![Clip { id: 1, start_beat: 4.0, ..window }];
        let track = Track { id: 1, clips, session_clips: vec![one_bar_cell], ..Track::default() };
        let placed = synth_clips_with_base(&song, &track, 120.0);
        let cell_base = placed[1].1;
        let sung = super::sung_notes(&song, &placed, &common::transpose::TrackTranspose::written(&song));
        let starts: Vec<f64> = sung.iter().map(|n| n.start_beat).collect();
        assert_eq!(starts, [7.0, 8.0, cell_base + 3.0, cell_base + 4.0]);
        let phrases = common::voicevox_phrase::split_into_phrases(&sung, 120.0);
        let spans: Vec<(f64, f64)> = phrases.iter().map(|p| (p.start_beat, p.end_beat)).collect();
        assert_eq!(spans, [(7.0, 9.0), (cell_base + 3.0, cell_base + 5.0)]);
    }

    /// セルに歌詞の本文を入れると、そのセルのノートがその字で歌う。取り消し 1 回で戻る。
    #[test]
    fn セルに入れた本文を_そのセルが歌う() {
        use crate::app::{AppEvent, ClipKey};
        use common::model::{ClipContent, MidiContent, Note, Scene};
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.scenes = vec![Scene::new(9)];
            let note = |id: u32| Note { id, start_beat: f64::from(id), duration_beats: 1.0, pitch: 60, ..Note::default() };
            let content_id = song.alloc_content(ClipContent::Midi(MidiContent { notes: vec![note(1), note(2)], ..MidiContent::default() }), String::new());
            let mut sung = cell(9, 4.0);
            sung.clip.content_id = content_id;
            song.tracks = vec![Track { id: 1, session_clips: vec![sung], next_clip_id: 10, ..Track::default() }];
        });
        let sings = |app: &crate::app::AppData| {
            let song = app.cur.song_doc.song();
            let placed = synth_clips_with_base(song, &song.tracks[0], 120.0);
            let sung = super::sung_notes(song, &placed, &common::transpose::TrackTranspose::written(song));
            sung.into_iter().map(|n| (n.clip_id, n.lyric)).collect::<Vec<_>>()
        };
        let before = sings(&app);
        let clip = ClipKey { track_id: 1, clip_id: 9 };
        app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetClipText { clip, text: "ゆき".into() }));
        assert_eq!(sings(&app), [(9, "ゆ".to_string()), (9, "き".to_string())]);
        app.handle_event(AppEvent::Undo);
        assert_eq!((sings(&app), before.len()), (before, 2));
    }

    #[test]
    fn cells_stay_after_the_arrangement_even_when_it_is_empty() {
        // アレンジのクリップが 1 つも無い (= セルだけのトラック) でも、原点は必ず
        // 正 — `cell_base_beat > 0.0` が builtin 側の「セルか」の判定なので、0 に
        // なると再生側がアレンジと取り違える。
        let track = Track { session_clips: vec![cell(1, 4.0)], ..Default::default() };
        let placed = synth_clips_with_base(&common::model::Song::default(), &track, 120.0);
        assert_eq!(placed.len(), 1);
        assert!(placed[0].1 > 0.0, "原点が 0 だとアレンジと区別できない");
    }
}
