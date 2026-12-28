//! 歌唱合成の**分割単位** — フレーズ (合成の単位) と 塊 (クエリの単位)。
//!
//! - フレーズ = 隙間ゼロで連続する note の極大列 (本家 `extractPhraseNotes` と同一定義)、
//!   かつ声 (speaker) が変わる位置でも切る。**クリップ境界では切らない**。休符なしで
//!   [`MAX_PHRASE_SECS`] より長く続く歌は、息継ぎを入れて割る ([`take_breaths`])。
//! - 塊 = 連続する複数フレーズ。`/sing_frame_audio_query` を 1 回投げる単位。
//!   既定 60 秒 (docs/plan_rmd_75_voicevox_phrase.md §0 (C) の実測)。
//!   切れ目は**窓の中で最も長い休符**に置く。
//!
//! ここで定義する型はすべて**プロセス内の計算専用**で IPC を渡らない
//! (アーキ不変条件 7 / `common/build.rs` の `WIRE_SOURCES` に足さない)。
//!
//! 分割の一次情報と実測は docs/plan_rmd_75_voicevox_phrase.md を参照。

use std::ops::Range;

use crate::model::Note;
use crate::plugin_metadata::NoteMetadata;
use crate::voicevox::{self, NotePlacement, SingQuery};
use crate::voicevox_frame_query::PhraseCut;

/// 塊 (= 1 クエリ) の既定の長さ (秒)。短いほど、塊ごとの音量のばらつきが大きい (0.27.0 で 60 秒 0.72 dB / 30 秒
/// 1.13 dB / 15 秒 1.53 dB。同じ楽譜を 2 回描くだけで 0.83 dB)。
pub const DEFAULT_CHUNK_SECS: f32 = 60.0;
/// 設定で受け付ける下限。
pub const MIN_CHUNK_SECS: f32 = 15.0;
/// 設定で受け付ける上限。クエリに要る engine の主記憶は長さの 2 乗ほどで増え、engine を止めるまで返らない
/// (0.27.0 で 60 秒 4 GB / 90 秒 12 GB / 120 秒 14 GB / 180 秒 40 GB)。長くしても音量は揃わない。
pub const MAX_CHUNK_SECS: f32 = 60.0;

/// 1 フレーズの最長 (秒)。`/frame_synthesis` に要る GPU のメモリは長さで決まる (0.27.0 のソングの歌手で
/// 12 秒まで 3.7 GB / 20 秒まで 4.7 GB / 24 秒 5.7 GB。48 秒は 8 GB のカードで失敗する)。
pub const MAX_PHRASE_SECS: f64 = 15.0;
/// 息継ぎの長さ (秒)。次の note の子音 (3〜10 frame) が入る長さ。
const BREATH_SECS: f64 = 0.15;
// フレーズは割らずに塊へ入れるので、どの塊にも収まること。
const _: () = assert!(MAX_PHRASE_SECS <= MIN_CHUNK_SECS as f64);

/// フレーズ切り出しのパディング (前後、秒)。0.25 系の実測で 0.5 s が最良
/// (0.12 s → 2.88 dB / **0.5 s → 0.67 dB** / 1.0 s → 1.60 dB / 4.0 s → 0.56 dB。非単調なので
/// 「長ければ良い」ではない)。
pub const PHRASE_PAD_SECS: f64 = 0.5;
/// 同 frame 数 = `round(PHRASE_PAD_SECS * FRAME_RATE)` = 47。
/// **塊 query の端 rest でもある** — 端 rest をこの値にしておくと、先頭フレーズの
/// `[origin - PAD, ..)` と末尾フレーズの `[.., origin + len + PAD)` がちょうど塊の
/// frame 範囲の端に一致し、どのフレーズでも切り出し窓がクランプ不要になる。
pub const PHRASE_PAD_FRAMES: i64 = 47;

/// 合成 1 単位。プロセス内の計算専用 (IPC を渡らない)。
#[derive(Debug, Clone)]
pub struct Phrase {
    /// 解決済みの歌唱 style id ([`voicevox::singer_or_default`])。
    pub speaker_id: u32,
    /// このフレーズの note (song-absolute beat、start 昇順)。`build_sing_query*` に
    /// そのまま渡せる。
    ///
    /// **不変条件: ここに入る note は必ず query に載る** —
    /// `place_sing_notes(&notes, bpm, _)` が 1 件も落とさない。
    /// 落ちる note を残すと [`crate::voicevox::carry_vowel_after`] が
    /// query に載らない note の母音まで数えてしまい、`emit_sing_query` 側の
    /// 持ち越し母音の連鎖とずれる (= キャッシュキーの楽譜と実際に歌われた歌詞が食い違う)。
    pub notes: Vec<Note>,
    /// `notes` と同じ index の安定 note_id (`plugin_metadata::sing_note_id`)。歌い継いだ note
    /// ([`take_breaths`]) は、どの片も元の note の id を持つ。
    pub note_ids: Vec<u32>,
    /// このフレーズに note を持つ clip の id (昇順・重複なし)。進捗表示のクリップ帰属。
    pub clip_ids: Vec<u32>,
    /// フレーズ先頭で有効な持ち越し母音 (長音符「ー」の解決)。
    pub carry_in: Option<char>,
    /// フレーズ先頭 note の `start_beat` (song-absolute)。
    pub start_beat: f64,
    /// フレーズ末尾 note の終端 beat (song-absolute)。
    pub end_beat: f64,
    /// 前後の休符の長さ (frame)。[`PHRASE_PAD_FRAMES`] で頭打ち (それより遠い隣は、切り出しの窓に入らない)。短い休符は
    /// 歌を変える — 次の子音が入り切らなければ、エンジンが子音を縮める。
    pub rests: [i64; 2],
}

impl Phrase {
    /// このフレーズだけの楽譜。
    #[must_use]
    pub fn score(&self, bpm: f32) -> SingQuery {
        voicevox::build_sing_query_with(&self.notes, bpm, self.carry_in)
    }
}

/// 塊 1 個ぶんの `/sing_frame_audio_query` body と、各フレーズが塊 frame 空間で
/// 占める範囲。プロセス内の計算専用 (IPC を渡らない)。
#[derive(Debug, Clone)]
pub struct ChunkQuery {
    /// `POST /sing_frame_audio_query` に渡す JSON body。
    pub json: String,
    /// `phrases` と同じ index。`[origin, origin + len)` = そのフレーズの
    /// **先頭 note の開始 frame 〜 末尾 note の終端 frame** (塊 query の絶対 frame)。
    phrase_windows: Vec<Range<i64>>,
    /// 塊 query の総 frame 数 (= `phrase_windows` 末尾 + [`PHRASE_PAD_FRAMES`])。
    /// engine 応答の frame 数と一致するはず。
    pub total_frames: i64,
}

impl ChunkQuery {
    /// `local` 番目のフレーズを、この塊の答えから切り出す範囲。前後に [`PHRASE_PAD_FRAMES`] ずつの余白を付ける
    /// (塊の端の休符も同じ長さなので、どのフレーズでも塊に収まる)。
    #[must_use]
    pub fn cut(&self, local: usize) -> PhraseCut {
        let at = |frame: i64| usize::try_from(frame).unwrap_or(0);
        let notes = &self.phrase_windows[local];
        PhraseCut {
            window: at(notes.start - PHRASE_PAD_FRAMES)..at(notes.end + PHRASE_PAD_FRAMES),
            // 塊の先頭のフレーズの手前は、端の休符だけ。
            prev_end: local.checked_sub(1).map_or(0, |prev| at(self.phrase_windows[prev].end)),
            end: at(notes.end),
        }
    }
}

/// `a_beat` → `b_beat` の秒数。
fn seconds(a_beat: f64, b_beat: f64, bpm: f32) -> f64 {
    (b_beat - a_beat) * 60.0 / f64::from(bpm.max(0.001))
}

fn end_beat(e: &NoteMetadata) -> f64 {
    e.start_beat + e.duration_beats
}

fn to_note(e: &NoteMetadata) -> Note {
    Note {
        id: 0,
        start_beat: e.start_beat,
        duration_beats: e.duration_beats,
        pitch: e.pitch,
        velocity: e.velocity,
        lyric: (!e.lyric.is_empty()).then(|| e.lyric.clone()),
        muted: false,
        // 歌唱は事前合成なので確率の対象外 (`Note::probability`)。
        probability: crate::model::FULL_NOTE_PROBABILITY,
    }
}

/// `entries` をフレーズへ割る。戻り値は **speaker id 昇順 → start_beat 昇順**の
/// 決定論的な順序。
///
/// フレーズは「隙間ゼロで続く note の極大列」。`clip_id` は**切れ目にしない**
/// (クリップは content への窓にすぎず、音楽的な切れ目と一致しない)。長すぎる列は [`take_breaths`] が割る。
#[must_use]
pub fn split_into_phrases(entries: &[NoteMetadata], bpm: f32) -> Vec<Phrase> {
    // speaker (解決済み) でグルーピング。BTreeMap で speaker id 昇順 = 決定論的順序。
    let mut by_speaker: std::collections::BTreeMap<u32, Vec<&NoteMetadata>> =
        std::collections::BTreeMap::new();
    for e in entries {
        by_speaker.entry(voicevox::singer_or_default(e.speaker_id)).or_default().push(e);
    }

    let mut out: Vec<Phrase> = Vec::new();
    for (speaker_id, group) in by_speaker {
        let notes: Vec<Note> = group.iter().map(|e| to_note(e)).collect();

        // 「どの note が載るか」「どこで隙間ゼロか」の SSoT。端 rest は全 placement に
        // 一律で足されるだけなのでフレーズ境界には影響しない
        // (`edge_rest_frames_shifts_every_placement_uniformly` が保証)。既定値を渡して
        // 「分割は単体 query の空間で見る」を明示する。
        let placements =
            voicevox::place_sing_notes(&notes, bpm, i64::from(voicevox::REST_FRAMES));

        // 隙間 (end != 次の start) で切る。1 グループは単一 speaker なので声による
        // 追加の切断は不要 (グルーピングが先に効いている)。
        let first = out.len();
        let mut carry: Option<char> = None;
        let mut cell = 0.0;
        for run in placements.chunk_by(|a, b| a.end_frame == b.start_frame) {
            let run: Vec<NoteMetadata> = run.iter().map(|p| group[p.index].clone()).collect();
            // 別のセルは曲の続きではないので、前の母音を伸ばさない (区間の間には必ず休符がある)。
            let base = run[0].cell_base_beat;
            if base != cell {
                (cell, carry) = (base, None);
            }
            for part in take_breaths(run, bpm) {
                let Some(phrase) = phrase_from(speaker_id, part, carry, bpm) else { continue };
                carry = voicevox::carry_vowel_after(&phrase.notes, carry);
                out.push(phrase);
            }
        }
        for i in first + 1..out.len() {
            let rest = seconds(out[i - 1].end_beat, out[i].start_beat, bpm);
            let rest = voicevox::beat_offset_to_frame(rest, 1.0).clamp(0, PHRASE_PAD_FRAMES);
            out[i - 1].rests[1] = rest;
            out[i].rests[0] = rest;
        }
    }
    out
}

/// 隙間ゼロで続く `run` を、それぞれ [`MAX_PHRASE_SECS`] に収まる片へ割る (収まっていればそのまま)。
///
/// 割る所では息を継ぐ = 手前の note の終わりを [`BREATH_SECS`] 早める。後は休符で分かれたフレーズと同じになり、
/// 次の note の子音もその休符に入る。場所は、上限の後ろ半分で一番長い note の後ろ (歌の切れ目に近く、縮めても目立たない)。
/// 1 音で上限を超える note は長音符で歌い継ぐ。
///
/// 長さの比較は丸めて行う — 位置の計算誤差で割り方が変わると、クリップを動かしただけで歌い直しになる。
fn take_breaths(run: Vec<NoteMetadata>, bpm: f32) -> Vec<Vec<NoteMetadata>> {
    const EPS_BEATS: f64 = 1e-6;
    let beats = |secs: f64| secs * f64::from(bpm.max(0.001)) / 60.0;
    let (max, breath) = (beats(MAX_PHRASE_SECS), beats(BREATH_SECS));
    let too_long = run
        .first()
        .zip(run.last())
        .is_some_and(|(a, b)| end_beat(b) - a.start_beat > max + EPS_BEATS);
    if !too_long {
        return vec![run];
    }

    // 重なりは次の note の頭で切れる (`place_sing_notes` と同じ)。1 音で上限を超えるぶんは、等分して歌い継ぐ。
    let mut notes: Vec<NoteMetadata> = Vec::with_capacity(run.len());
    for (i, note) in run.iter().enumerate() {
        let next = run.get(i + 1).map_or(f64::INFINITY, |n| n.start_beat);
        // 壊れた project の巨大な長さで片が溢れないよう、4 時間ぶんで止める。
        let len = (end_beat(note).min(next) - note.start_beat).min(max * 1000.0);
        let parts = ((len - EPS_BEATS) / max).ceil().max(1.0) as usize;
        for part in 0..parts {
            let mut piece = note.clone();
            piece.duration_beats = len / parts as f64;
            piece.start_beat += piece.duration_beats * part as f64;
            if part > 0 {
                piece.lyric = voicevox::PROLONGED_SOUND_MARK.to_string();
            }
            notes.push(piece);
        }
    }

    let mut out: Vec<Vec<NoteMetadata>> = Vec::new();
    loop {
        let head = notes[0].start_beat;
        let left = notes.last().map_or(0.0, |n| end_beat(n) - head);
        if left <= max + EPS_BEATS {
            out.push(notes);
            return out;
        }
        // 最後の 1〜2 音だけが息継ぎの後ろに取り残されないよう、上限の 1/4 は残す。
        let reach = max.min(left - max / 4.0);
        let fits = notes.partition_point(|n| end_beat(n) - head <= reach + EPS_BEATS).max(1);
        let half = notes[..fits].partition_point(|n| end_beat(n) - head < max / 2.0 - EPS_BEATS);
        // 同じ長さなら後ろの方 (`max_by_key` は最後の最大を返す)。
        let length = |i: &usize| (notes[*i].duration_beats / EPS_BEATS).round() as i64;
        let cut = (half..fits).max_by_key(length).unwrap_or(fits - 1);
        let rest = notes.split_off(cut + 1);
        let last = &mut notes[cut];
        last.duration_beats -= breath.min(last.duration_beats / 2.0);
        out.push(std::mem::replace(&mut notes, rest));
    }
}

/// 片 1 つをフレーズにする。歌う note が残らなければ `None`。
///
/// **フレーズローカル格子の不動点まで絞る。** 分割はグループ全体を基準に丸めた位置で行うが、実際に query を
/// 組むのは常に**フレーズ先頭 note を基準**にした格子 (`build_sing_query_with` も [`build_chunk_query`] も
/// `place_sing_notes(&ph.notes, bpm, _)`)。基準が違うと、ごく短い note が片方だけで「短すぎて歌えない」として
/// 落ちることがある。
///
/// 落ちた note を `Phrase::notes` に残したままにすると、[`crate::voicevox::carry_vowel_after`] が
/// **query に載らない note の母音まで数えて** carry を進めてしまい、`emit_sing_query` 側の連鎖とずれる
/// = キャッシュキーの楽譜と実際に歌われた歌詞が食い違う。ここで揃えておけば「`Phrase::notes` は必ず query に
/// 載る」が不変条件になる。
fn phrase_from(
    speaker_id: u32,
    mut part: Vec<NoteMetadata>,
    carry_in: Option<char>,
    bpm: f32,
) -> Option<Phrase> {
    // 絞るたびに基準 note が変わり得るので不動点まで回す (各回で必ず 1 件以上減るので停止する。現実の
    // 入力では 1 回目で確定する)。
    let notes = loop {
        let notes: Vec<Note> = part.iter().map(to_note).collect();
        let local = voicevox::place_sing_notes(&notes, bpm, 0);
        if local.len() == notes.len() {
            break notes;
        }
        part = local.iter().map(|p| part[p.index].clone()).collect();
    };
    let mut clip_ids: Vec<u32> = part.iter().map(|e| e.clip_id).collect();
    clip_ids.sort_unstable();
    clip_ids.dedup();
    Some(Phrase {
        speaker_id,
        notes,
        note_ids: part.iter().map(|e| e.note_id).collect(),
        clip_ids,
        carry_in,
        start_beat: part.first()?.start_beat,
        end_beat: end_beat(part.last()?),
        rests: [PHRASE_PAD_FRAMES; 2],
    })
}

/// フレーズ列 ([`split_into_phrases`] の戻り値) を塊へまとめる。塊 = 同じ speaker の連続したフレーズの index 範囲。
/// `chunk_secs` は呼び出し側で `MIN_CHUNK_SECS..=MAX_CHUNK_SECS` にクランプ済みであること。
///
/// **フレーズは割らない** ([`MAX_PHRASE_SECS`] 以下なので、どの塊にも収まる)。
/// 切れ目は「窓の中で最も長い休符」に置く (同点なら長い塊を選ぶ)。
#[must_use]
pub fn group_into_chunks(phrases: &[Phrase], bpm: f32, chunk_secs: f32) -> Vec<Range<usize>> {
    let mut chunks: Vec<Range<usize>> = Vec::new();
    let limit = f64::from(chunk_secs);
    let mut g_start = 0usize;
    while g_start < phrases.len() {
        // 同一 speaker の連続列 [g_start, g_end)。
        let speaker_id = phrases[g_start].speaker_id;
        let mut g_end = g_start;
        while g_end < phrases.len() && phrases[g_end].speaker_id == speaker_id {
            g_end += 1;
        }

        let mut s = g_start;
        while s < g_end {
            // (1) `[s, k)` の長さが chunk_secs 以下になる最大の k (最低 s + 1)。
            let mut k_max = s + 1;
            let mut k = s + 2;
            while k <= g_end {
                if seconds(phrases[s].start_beat, phrases[k - 1].end_beat, bpm) <= limit {
                    k_max = k;
                    k += 1;
                } else {
                    break;
                }
            }
            // (2) グループ末尾まで入るならそれで終わり。
            if k_max >= g_end {
                chunks.push(s..g_end);
                s = g_end;
                continue;
            }
            // (3) 長さが chunk_secs の半分以上になる最小の k (無ければ k_max)。
            let mut k_lo = k_max;
            for k in (s + 1)..=k_max {
                if seconds(phrases[s].start_beat, phrases[k - 1].end_beat, bpm) >= limit * 0.5 {
                    k_lo = k;
                    break;
                }
            }
            // その範囲で「休符が最長」の位置を選ぶ (同点なら大きい k = 長い塊)。
            let mut best_k = k_lo;
            let mut best_rest = f64::NEG_INFINITY;
            for k in k_lo..=k_max {
                let rest = phrases[k].start_beat - phrases[k - 1].end_beat;
                if rest >= best_rest {
                    best_rest = rest;
                    best_k = k;
                }
            }
            chunks.push(s..best_k);
            s = best_k;
        }
        g_start = g_end;
    }
    chunks
}

/// 塊 query を「**各フレーズの単体 query と 1 frame もずれない格子**」で組む。
///
/// 素朴に `build_sing_query(塊の全 note)` を投げると、丸めの基準 (`base_beat`) が
/// フレーズ単体 query と違うため (1) フレーズ内 2 音目以降が最大 ±1 frame ずれ、
/// (2) ごく短い note が塊側だけで落ちてフレーズが無音になり得る。
/// ここでは **フレーズごとに `place_sing_notes(&ph.notes, bpm, 0)` を掛け**、その
/// 相対格子を平行移動して連結するので、どちらも原理的に起きない。
///
/// `phrases` は同一 speaker の連続列 (= [`group_into_chunks`] が返した範囲)。
#[must_use]
pub fn build_chunk_query(phrases: &[Phrase], bpm: f32) -> ChunkQuery {
    let pad = PHRASE_PAD_FRAMES;
    let (base, carry_in) = phrases.first().map_or((0.0, None), |p| (p.start_beat, p.carry_in));

    let mut chunk_notes: Vec<Note> = Vec::new();
    let mut placements: Vec<NotePlacement> = Vec::new();
    let mut phrase_windows: Vec<Range<i64>> = Vec::with_capacity(phrases.len());
    let mut note_base = 0usize;
    let mut prev_end = pad;

    for (i, ph) in phrases.iter().enumerate() {
        // フレーズローカル配置 (端 rest 0 = 先頭 note が frame 0)。
        let local = voicevox::place_sing_notes(&ph.notes, bpm, 0);
        debug_assert!(
            !local.is_empty(),
            "phrase notes come from place_sing_notes so the first note is never dropped"
        );
        if local.is_empty() {
            // 防御 (到達しない): この塊では歌われない = 空窓。
            phrase_windows.push(prev_end..prev_end);
            chunk_notes.extend(ph.notes.iter().cloned());
            note_base += ph.notes.len();
            continue;
        }
        let len_i = local[local.len() - 1].end_frame;
        let natural = voicevox::beat_offset_to_frame(seconds(base, ph.start_beat, bpm), 1.0);
        // フレーズ間には必ず休符があるが、フレーズローカル配置に組み替えた結果その
        // 隙間が縮むことがある。0 だと `emit_sing_query` が rest を挿入せず **隣接フレーズが engine から見て 1 本に融合**し、
        // 1 frame だと engine が落とすので、休符の最短は空ける。ずれるのは塊内の休符長だけで、各フレーズの音の中身にも、
        // 曲上の配置にも影響しない (配置は曲 sample 空間で拍から直接決める)。
        let origin = if i == 0 { pad } else { (pad + natural).max(prev_end + voicevox::MIN_REST_FRAMES) };

        for p in &local {
            placements.push(NotePlacement {
                index: note_base + p.index,
                start_frame: origin + p.start_frame,
                end_frame: origin + p.end_frame,
            });
        }
        chunk_notes.extend(ph.notes.iter().cloned());
        note_base += ph.notes.len();
        phrase_windows.push(origin..origin + len_i);
        prev_end = origin + len_i;
    }

    let q = voicevox::emit_sing_query(&chunk_notes, &placements, pad, carry_in);
    ChunkQuery {
        json: q.json,
        phrase_windows,
        total_frames: prev_end + pad,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn meta(note_id: u32, clip_id: u32, speaker_id: u32, start: f64, dur: f64, lyric: &str) -> NoteMetadata {
        NoteMetadata {
            note_id,
            start_beat: start,
            duration_beats: dur,
            pitch: 60,
            velocity: 100,
            lyric: lyric.to_string(),
            clip_id,
            speaker_id,
            cell_base_beat: 0.0,
        }
    }

    fn note(start: f64, dur: f64, lyric: &str) -> Note {
        Note {
            id: 0,
            start_beat: start,
            duration_beats: dur,
            pitch: 60,
            velocity: 100,
            lyric: Some(lyric.to_string()),
            muted: false,
            probability: 100,
        }
    }

    /// 手組みの 1 note フレーズ (build_chunk_query の入力を直接作るとき用)。
    fn phrase_at(start: f64, dur: f64) -> Phrase {
        Phrase {
            speaker_id: 3061,
            notes: vec![note(start, dur, "ら")],
            note_ids: vec![0],
            clip_ids: vec![0],
            carry_in: None,
            start_beat: start,
            end_beat: start + dur,
            rests: [PHRASE_PAD_FRAMES; 2],
        }
    }

    /// 塊 query JSON を `(key, frame_length)` 列へ。
    fn parse_entries(json: &str) -> Vec<(Option<i64>, i64)> {
        let v: Value = serde_json::from_str(json).expect("chunk query is not valid JSON");
        v["notes"]
            .as_array()
            .expect("notes array")
            .iter()
            .map(|n| (n["key"].as_i64(), n["frame_length"].as_i64().unwrap_or(0)))
            .collect()
    }

    /// 塊 query JSON を独立に走査して、note エントリの **絶対開始 frame** 列を得る
    /// (= 本番の placements とは別経路)。
    fn note_starts_from_json(json: &str) -> Vec<i64> {
        let mut cursor = 0i64;
        let mut out = Vec::new();
        for (key, len) in parse_entries(json) {
            if key.is_some() {
                out.push(cursor);
            }
            cursor += len;
        }
        out
    }

    #[test]
    fn phrases_break_only_on_gaps() {
        // 隙間ゼロで続く 4 note は 1 フレーズ。
        let entries: Vec<NoteMetadata> = (0..4)
            .map(|i| meta(i, 1, 3061, f64::from(i), 1.0, "ら"))
            .collect();
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 1);
        assert_eq!(ph[0].notes.len(), 4);

        // 間に休符を挟むと 2 つ。
        let entries = vec![
            meta(0, 1, 3061, 0.0, 1.0, "ら"),
            meta(1, 1, 3061, 1.0, 1.0, "ら"),
            meta(2, 1, 3061, 4.0, 1.0, "ら"),
            meta(3, 1, 3061, 5.0, 1.0, "ら"),
        ];
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 2);
        assert_eq!(ph[0].notes.len(), 2);
        assert_eq!(ph[1].notes.len(), 2);
        assert_eq!(ph[0].start_beat, 0.0);
        assert_eq!(ph[0].end_beat, 2.0);
        assert_eq!(ph[1].start_beat, 4.0);
        assert_eq!(ph[1].end_beat, 6.0);
        assert_eq!(ph[0].note_ids, vec![0, 1]);
        assert_eq!(ph[1].note_ids, vec![2, 3]);
    }

    #[test]
    fn phrases_never_cross_speakers() {
        // 同じ時刻に別 speaker の note があっても混ざらない (声ごとに独立の列)。
        let entries = vec![
            meta(0, 1, 3061, 0.0, 1.0, "ら"),
            meta(1, 2, 6000, 1.0, 1.0, "ら"),
            meta(2, 1, 3061, 1.0, 1.0, "ら"),
        ];
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 2, "speaker ごとに 1 フレーズ");
        // speaker id 昇順 (決定論的)。
        assert_eq!(ph[0].speaker_id, 3061);
        assert_eq!(ph[1].speaker_id, 6000);
        assert_eq!(ph[0].notes.len(), 2);
        assert_eq!(ph[1].notes.len(), 1);
    }

    #[test]
    fn phrases_ignore_clip_boundaries() {
        // clip_id が途中で変わっても、隙間ゼロなら 1 フレーズ。両方の clip が
        // `clip_ids` に入る (= クリップ上スピナーが両方点く根拠)。
        let entries = vec![
            meta(0, 7, 3061, 0.0, 1.0, "ら"),
            meta(1, 9, 3061, 1.0, 1.0, "ら"),
        ];
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 1);
        assert_eq!(ph[0].clip_ids, vec![7, 9]);
    }

    /// `Phrase::notes` は **必ず query に載る集合**であること。
    ///
    /// フレーズ分割はグループ全体を基準にした格子で行うが、query を組むのは常に
    /// フレーズ先頭 note を基準にした格子なので、ごく短い note が片方だけで
    /// 「短すぎて歌えない」として落ちることがある。落ちた note を残すと
    /// `carry_vowel_after` が query に載らない母音まで数え、`emit_sing_query` 側の
    /// 連鎖とずれる = **キャッシュキーの楽譜と実際に歌われた歌詞が食い違う**。
    #[test]
    fn phrase_notes_all_survive_the_phrase_local_grid() {
        let bpm = 93.7f32;
        // グループ格子では 4 件残るが、フレーズローカル格子では 1 件落ちる並び。
        let raw = [
            (0.0, 0.5),
            (1.622_921_656_887_116_5, 0.010_992_623_340_540_112),
            (1.633_914_280_227_656_7, 0.007_942_691_540_579_139),
            (1.641_856_971_768_235_9, 0.5),
        ];
        let entries: Vec<NoteMetadata> = raw
            .iter()
            .enumerate()
            .map(|(i, &(s, d))| meta(i as u32, 1, 3061, s, d, "ら"))
            .collect();
        let ph = split_into_phrases(&entries, bpm);
        assert!(!ph.is_empty());
        let kept: usize = ph.iter().map(|p| p.notes.len()).sum();
        assert!(kept < raw.len(), "この入力は実際に 1 件落ちる (test の前提): {kept}");
        for p in &ph {
            let local = voicevox::place_sing_notes(&p.notes, bpm, 0);
            assert_eq!(local.len(), p.notes.len(), "notes は全部 query に載る");
            assert_eq!(p.note_ids.len(), p.notes.len(), "平行配列が揃っている");
            // 単体 query も同じ集合を残す = carry の連鎖が split 側と一致する。
            let solo = p.score(bpm);
            assert_eq!(solo.notes.len(), p.notes.len());
            assert_eq!(
                solo.carry_out,
                voicevox::carry_vowel_after(&p.notes, p.carry_in),
                "carry の SSoT が割れていない"
            );
        }
    }

    #[test]
    fn carry_in_flows_between_phrases() {
        // 「ら」で終わるフレーズの次のフレーズの carry_in が Some('あ')。
        let entries = vec![
            meta(0, 1, 3061, 0.0, 1.0, "ら"),
            meta(1, 1, 3061, 4.0, 1.0, "ー"),
        ];
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 2);
        assert_eq!(ph[0].carry_in, None);
        assert_eq!(ph[1].carry_in, Some('あ'));
    }

    #[test]
    fn chunks_cut_at_the_longest_rest() {
        // bpm 120 → 1 拍 0.5 秒。1 拍の note を 0/2/4/…/38 拍に置く (= 20 フレーズ)。
        // うち 1 か所だけ休符を長くしておくと、その位置で切れる。
        let mut entries: Vec<NoteMetadata> = Vec::new();
        let mut beat = 0.0;
        for i in 0..20u32 {
            entries.push(meta(i, 1, 3061, beat, 1.0, "ら"));
            // 12 番目の後だけ長い休符 (それ以外は 1 拍の休符)。
            beat += if i == 11 { 9.0 } else { 2.0 };
        }
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 20);
        // 全長は 20 フレーズ ≈ 24 秒。chunk_secs 15 秒 → 半分 (7.5 秒) 以上で
        // 最長休符 = phrase 12 の手前。
        let chunks = group_into_chunks(&ph, 120.0, 15.0);
        assert!(chunks.len() >= 2, "分割される: {chunks:?}");
        assert_eq!(chunks[0], 0..12, "最長休符の位置で切れる");
        assert_eq!(chunks[1].start, 12);
    }

    /// 休符なしで長く続く歌は、上限の後ろ半分で一番長い音の後ろで息を継ぐ。note は落とさず、どの塊にも収まる。
    #[test]
    fn long_runs_take_breaths() {
        // 120 BPM (1 拍 0.5 秒) で 1 拍の音を隙間なく並べ、21 番目だけ 2 拍に伸ばす。全部で 41 秒。
        let split = |offset: f64| {
            let start = |i: u32| offset + f64::from(i) + f64::from(u8::from(i > 20));
            let len = |i: u32| if i == 20 { 2.0 } else { 1.0 };
            let entries: Vec<NoteMetadata> =
                (0..81).map(|i| meta(i, 1, 3061, start(i), len(i), "ら")).collect();
            split_into_phrases(&entries, 120.0)
        };
        let ids = |ph: &[Phrase]| -> Vec<Vec<u32>> { ph.iter().map(|p| p.note_ids.clone()).collect() };
        let ph = split(0.0);
        let range = |r: Range<u32>| r.collect::<Vec<u32>>();
        // 2 つ目は、残り (30 秒) の最後が短い切れ端にならない所までで割る。
        assert_eq!(ids(&ph), [range(0..21), range(21..51), range(51..81)]);
        for w in ph.windows(2) {
            let rest = seconds(w[0].end_beat, w[1].start_beat, 120.0);
            assert!((rest - BREATH_SECS).abs() < 1e-6, "息継ぎ {rest} 秒");
        }
        let chunks = group_into_chunks(&ph, 120.0, MIN_CHUNK_SECS);
        for c in &chunks {
            let secs = seconds(ph[c.start].start_beat, ph[c.end - 1].end_beat, 120.0);
            assert!(secs <= MAX_PHRASE_SECS + 1e-6, "{secs} 秒の塊");
        }
        // 動かしただけでは割り方は変わらない (計算誤差で変わると、全部歌い直しになる)。
        assert_eq!(ids(&split(1000.0 / 3.0)), ids(&ph));
        // 上限を 1 音だけ超える列でも、最後の 1 音を切れ端にしない。
        let entries: Vec<NoteMetadata> = (0..31).map(|i| meta(i, 1, 3061, f64::from(i), 1.0, "ら")).collect();
        assert_eq!(ids(&split_into_phrases(&entries, 120.0)), [range(0..23), range(23..31)]);
    }

    /// 隣までの休符は、切り出しの窓に隣が入る間だけ区別する (離れた隣を動かしても、歌い直さない)。
    #[test]
    fn rests_matter_only_while_the_neighbour_is_close() {
        // 120 BPM: 0.1 拍 = 4.69 frame、1 拍 = 46.875 frame。
        let entries =
            [(0.0, 1.0), (1.1, 1.0), (3.1, 1.0), (8.0, 1.0)].map(|(s, d)| meta(0, 1, 3061, s, d, "ら"));
        let rests: Vec<[i64; 2]> = split_into_phrases(&entries, 120.0).iter().map(|p| p.rests).collect();
        assert_eq!(rests, [[47, 5], [5, 47], [47, 47], [47, 47]]);
    }

    /// セルは曲の続きではないので、手前の区間の母音を伸ばさない (アレンジを直すたびに、セルの歌まで変わる)。
    #[test]
    fn cells_do_not_inherit_the_vowel() {
        let cell = |base: f64| NoteMetadata { cell_base_beat: base, ..meta(1, 2, 3061, base, 1.0, "ー") };
        let entries = [meta(0, 1, 3061, 0.0, 1.0, "こ"), cell(8.0), cell(16.0)];
        let carry: Vec<Option<char>> = split_into_phrases(&entries, 120.0).iter().map(|p| p.carry_in).collect();
        assert_eq!(carry, [None, None, None]);
    }

    /// 1 音で上限を超える note は長音符で歌い継ぐ (歌詞を繰り返さない)。どの片も元の note の id を持つ。
    #[test]
    fn a_long_note_is_held_over() {
        let ph = split_into_phrases(&[meta(7, 1, 3061, 0.0, 80.0, "さ")], 120.0);
        let sung: Vec<(Option<&str>, Option<char>, u32)> =
            ph.iter().map(|p| (p.notes[0].lyric.as_deref(), p.carry_in, p.note_ids[0])).collect();
        assert_eq!(sung, [(Some("さ"), None, 7), (Some("ー"), Some('あ'), 7), (Some("ー"), Some('あ'), 7)]);
    }

    #[test]
    fn chunks_are_deterministic() {
        // 同じ入力で 2 回呼んで完全一致 (キャッシュキーの前提)。
        let mut entries: Vec<NoteMetadata> = Vec::new();
        let mut beat = 0.0;
        for i in 0..30u32 {
            entries.push(meta(i, 1, if i % 3 == 0 { 6000 } else { 3061 }, beat, 1.0, "ら"));
            beat += 2.0;
        }
        let a = split_into_phrases(&entries, 120.0);
        let b = split_into_phrases(&entries, 120.0);
        let key = |v: &[Phrase]| -> Vec<(u32, f64, f64, Vec<u32>)> {
            v.iter()
                .map(|p| (p.speaker_id, p.start_beat, p.end_beat, p.note_ids.clone()))
                .collect()
        };
        assert_eq!(key(&a), key(&b));
        let chunks = group_into_chunks(&a, 120.0, 15.0);
        assert_eq!(chunks, group_into_chunks(&b, 120.0, 15.0));
        // 塊は phrases を順に、過不足なく覆う。
        assert_eq!(chunks.iter().cloned().flatten().collect::<Vec<_>>(), (0..a.len()).collect::<Vec<_>>());
    }

    #[test]
    fn chunk_query_grid_matches_each_phrase_solo_query() {
        // **この計画の核**: 塊 query の frame 格子が、各フレーズの単体 query と
        // 1 frame もずれないこと。突き合わせは 2 つの独立な経路 (塊 JSON を走査した
        // 絶対 frame 列 と `build_sing_query_with` の placement) で行う。
        let mut entries: Vec<NoteMetadata> = Vec::new();
        let mut id = 0u32;
        for (start, n) in [(0.0, 3usize), (5.0, 4), (11.5, 2)] {
            for k in 0..n {
                entries.push(meta(id, 1, 3061, start + k as f64 * 0.75, 0.75, "ら"));
                id += 1;
            }
        }
        let ph = split_into_phrases(&entries, 132.0);
        assert_eq!(ph.len(), 3, "3 フレーズ");
        let cq = build_chunk_query(&ph, 132.0);
        let chunk_starts = note_starts_from_json(&cq.json);

        let mut cursor = 0usize;
        for (i, p) in ph.iter().enumerate() {
            let solo = p.score(132.0);
            let n = solo.notes.len();
            let chunk_rel: Vec<i64> = chunk_starts[cursor..cursor + n]
                .iter()
                .map(|f| f - cq.phrase_windows[i].start)
                .collect();
            let solo_rel: Vec<i64> = solo
                .notes
                .iter()
                .map(|p| p.start_frame - i64::from(voicevox::REST_FRAMES))
                .collect();
            assert_eq!(chunk_rel, solo_rel, "phrase {i} の相対 frame 列");
            cursor += n;
        }
        assert_eq!(cursor, chunk_starts.len(), "塊 note 数 = 各フレーズの合計");
    }

    #[test]
    fn chunk_query_keeps_every_note_the_solo_query_keeps() {
        // 最短の note を含むフレーズでも、単体 query に載った note が塊 query から
        // 落ちないこと (= 「フレーズが無音になる」の回帰)。塊が自分の base_beat で
        // 丸め直すと、最短の note が「短すぎて歌えない」として落ちる側に
        // 転び得る — `build_chunk_query` はフレーズローカル配置を平行移動するので起きない。
        //
        // 短い note のちょうど 2 frame (= 最短) 後に次の note を置くと、隙間ゼロ = 同一フレーズになる。
        let f = voicevox::frames_to_beats(2.0, 120.0);
        let entries = vec![
            meta(0, 1, 3061, 0.0, 0.004, "ら"), // 最短に延ばされる
            meta(1, 1, 3061, f, 1.0, "ら"),
            meta(2, 1, 3061, 6.0, 0.004, "ら"),
            meta(3, 1, 3061, 6.0 + f, 1.0, "ら"),
        ];
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 2, "最短の note とその直後の note は同一フレーズ");
        assert_eq!(ph[0].notes.len(), 2);
        assert_eq!(ph[1].notes.len(), 2);
        let cq = build_chunk_query(&ph, 120.0);
        let chunk_note_count = parse_entries(&cq.json)
            .iter()
            .filter(|(key, _)| key.is_some())
            .count();
        let solo_total: usize = ph
            .iter()
            .map(|p| p.score(120.0).notes.len())
            .sum();
        assert_eq!(chunk_note_count, solo_total);
        assert!(solo_total >= 4, "最短の note も落ちない: {solo_total}");
    }

    #[test]
    fn chunk_query_windows_need_no_clamping() {
        // 先頭 / 末尾を含む全フレーズで `0 <= origin - PAD` かつ
        // `origin + len + PAD <= total_frames` (= 切り出し窓のクランプが不要)。
        let entries = vec![
            meta(0, 1, 3061, 0.0, 1.0, "ら"),
            meta(1, 1, 3061, 1.0, 1.0, "ら"),
            meta(2, 1, 3061, 6.0, 1.0, "ら"),
            meta(3, 1, 3061, 12.0, 1.0, "ら"),
        ];
        let ph = split_into_phrases(&entries, 120.0);
        assert_eq!(ph.len(), 3);
        let cq = build_chunk_query(&ph, 120.0);
        for (i, w) in cq.phrase_windows.iter().enumerate() {
            assert!(w.start - PHRASE_PAD_FRAMES >= 0, "phrase {i} の下端");
            assert!(
                w.end + PHRASE_PAD_FRAMES <= cq.total_frames,
                "phrase {i} の上端: {} + {PHRASE_PAD_FRAMES} > {}",
                w.end,
                cq.total_frames
            );
        }
        // total_frames は JSON の frame_length 総和と一致する (= engine の frame 数)。
        let total: i64 = parse_entries(&cq.json).iter().map(|(_, len)| len).sum();
        assert_eq!(total, cq.total_frames);
    }

    #[test]
    fn chunk_query_always_leaves_a_rest_between_phrases() {
        // フレーズローカル配置で隙間が 0 frame に丸まる入力でも、休符の最短は空ける
        // (0 だと engine から見て隣接フレーズが 1 本に融合し、1 frame だと engine が落とす)。
        // 入力は合成的 — 拍上の休符が 1 frame 未満に丸まる配置を直接組む。
        let phrases = vec![phrase_at(0.0, 1.0), phrase_at(1.005, 1.0)];
        let cq = build_chunk_query(&phrases, 120.0);
        assert_eq!(cq.phrase_windows.len(), 2);
        let rest = cq.phrase_windows[1].start - cq.phrase_windows[0].end;
        assert_eq!(rest, voicevox::MIN_REST_FRAMES, "windows={:?}", cq.phrase_windows);
        // 融合していないこと = JSON に rest エントリが 3 つ (start / 間 / end) ある。
        let rests = parse_entries(&cq.json)
            .iter()
            .filter(|(key, _)| key.is_none())
            .count();
        assert_eq!(rests, 3, "フレーズ間に rest が入る");
    }
}
