//! 行の供給元を、実際の 3 経路 (MIDI / オーディオクリップ / オートメーション) へ
//! 配る層 (`docs/plan_rmd_87_clip_launcher.md` §2.1)。
//!
//! **ループ端を跨ぐ buffer の分割はここだけが持つ。** `sequencer` /
//! `audio_clip_renderer` / `automation` の本体は「1 つの実効拍で 1 区間を描く」まま
//! 触らない — あちらに分岐を足すと `scripts/arch_lint_baseline.txt` の
//! FN-NESTING 天井 (どれも余裕ゼロ) を即座に超える。
//!
//! RT 安全: [`super::for_each_segment`] は確保なし・有界 (区間は必ず 1 frame 以上
//! 進むので反復は高々 `frames` 回)、この層も出力スライスを切り出すだけ。

use std::collections::HashMap;

use common::automation::LaneReader;
use common::model::{ClipContent, ContentId, Song};
use common::song_index::{LaneView, SongIndex};

use super::{RowPhase, RowTimeSource, for_each_segment};
use crate::buffer_tempo::BufferTempo;
use crate::audio_clip_renderer::{AudioClipRenderer, ClipRenderState, RowSource, render_audio_events};
use crate::note_ledger::NoteLedger;
use crate::pitch_map::PitchMap;
use crate::sequencer::{TimedNoteEvent, collect_events_for_buffer};

/// この行の MIDI イベントを 1 buffer 分集める。
///
/// アレンジ区間は `track.clips` を、ランチャー区間は **そのセル 1 つ**を源にする。
/// セルの `clip.start_beat` は 0 なので、区間の実効拍をそのまま渡せば既存の
/// クリップ窓の算術 (`content_window` / `content_to_song_beat`) がそのまま通る。
#[allow(clippy::too_many_arguments)]
pub fn collect_row_midi<'p>(
    song: Option<&Song>,
    // `song` と同じ snapshot の索引 (セル / clip / note を引く)。
    index: &SongIndex,
    track_idx: u32,
    src: RowTimeSource,
    sample_rate: u32,
    playhead_beats: f64,
    current_bpm: f32,
    frames: u32,
    // r.md #130 / #157: この行の鳴らす音の写像 (追従 → 移調)。移調量はアレンジ区間もセルの区間も同じ値
    // (曲のタイムラインのパラメーターで、セルの位相には依らない)。コードはセルの区間では曲の playhead の位置で引く。
    pitch: impl Into<PitchMap<'p>>,
    // 曲の続きを描かない拍 ([`crate::graph::step::BlockEvents::ends_at`])。セルには効かない。
    ends_at: Option<f64>,
    out: &mut Vec<TimedNoteEvent>,
    active_notes: &mut NoteLedger,
) {
    let pitch: PitchMap<'p> = pitch.into();
    let Some(song) = song else { return };
    let Some(track) = song.tracks.get(track_idx as usize) else { return };
    let bpf = beats_per_frame(current_bpm, sample_rate);
    // 直前の区間 (`(実効拍, セル id)`)。区間の切れ目で鳴っている note を止めるのに使う。
    //
    // **`src.head` の状態で初期化する。** `switch_frame == 0` (= 発火拍が buffer 先頭
    // ちょうど。量子化 Off や、境界が frame 0 に落ちたとき) だと head の区間が
    // 1 つも出ない (`emit_phase` の `from >= to`) ので、`None` 始まりだと tail の
    // 最初の区間で切れ目 flush が走らず、head で鳴っていた note の Off が
    // **二度と出ない** (次の停止 / seek / ループ巻き戻しまで鳴りっぱなし)。
    // `switch_frame > 0` のときは head の最初の区間がこれと同じ値を書くので、
    // 余計な flush は起きない (比較は厳密な `<` / `!=`)。
    let mut prev: Option<(f64, u32)> = src
        .head
        .effective_beat(playhead_beats)
        .map(|b| (b, src.head.cell_clip_id().unwrap_or(0)));
    // 区間が届いた最後の frame。ここが `frames` に届かない = **その先は無音**。
    let mut covered_to: u32 = 0;
    for_each_segment(src, playhead_beats, bpf, frames, |seg| {
        // **区間の切れ目では鳴っている note を必ず止める。**
        // ループで巻き戻る / 別のセルへ乗り換える瞬間は、次の区間の窓にその note の
        // Off が入らない (セル末尾ぴったりの note は「窓の右端」= 排他境界に居るため
        // 二度と出ない)。止めないと鳴りっぱなしになり、次の周の On も同じ音として
        // 潰れて **「1 小節しか鳴らない / セル全長の note が鳴らない」** になる。
        // アレンジのループ端で `queue_notes_off` がやっているのと同じ始末。
        if let Some((prev_beat, prev_cell)) = prev
            && (seg.beat < prev_beat || seg.cell_clip_id != prev_cell)
        {
            flush_active(out, active_notes, seg.start_frame);
        }
        prev = Some((seg.beat, seg.cell_clip_id));
        covered_to = seg.end_frame.min(frames);
        let (clips, clip_ranges, seg_pitch) = match seg.cell_clip_id {
            0 => (track.clips.as_slice(), index.track_clips(track_idx as usize), pitch),
            id => match index.track_cell(song, track_idx as usize, id) {
                // r.md #157: セルのノートのコードは曲の playhead の位置で引く (区間の中では実効拍と曲の拍が同じ速さで
                // 進むので、区間の差を足せばノートの開始の曲の拍になる。差は発火拍からの閉じた式 — buffer ごとに揺れない)。
                Some(cell) => (std::slice::from_ref(&cell.clip), None, pitch.for_cell(segment_offset(src, seg, playhead_beats, bpf))),
                None => return,
            },
        };
        collect_events_for_buffer(
            Some(song),
            index,
            track_idx,
            clips,
            clip_ranges,
            sample_rate,
            seg.beat,
            current_bpm,
            seg.frames(),
            seg.start_frame,
            seg_pitch,
            ends_at.filter(|_| seg.cell_clip_id == 0),
            out,
            active_notes,
        );
    });
    // **無音へ落ちる buffer では区間が 1 つも出ない** (行の停止 / 空セルのシーン
    // 発火 / ワンショットの終端 / フォローアクションの Stop / セルが消えた)。
    // 区間が来ないと上の切れ目 flush も走らないので、鳴っている note の Off が
    // 二度と出ず**鳴りっぱなし**になる。届かなかった frame から止める。
    if covered_to < frames {
        flush_active(out, active_notes, covered_to);
    }
}

/// この行のオーディオクリップを 1 buffer 分描く。
///
/// `render_audio_events` は出力へ **加算**するので、区間ごとに部分スライスを
/// 渡してよい (ゼロ化は呼び出し側が buffer 全体に 1 回だけ行う)。
#[allow(clippy::too_many_arguments)]
pub fn render_row_audio<'p>(
    renderer: &AudioClipRenderer,
    track_idx: usize,
    src: RowTimeSource,
    track_l: &mut [f32],
    track_r: &mut [f32],
    playhead_beats: f64,
    tempo: impl Into<BufferTempo>,
    sample_rate: u32,
    frames: u32,
    // r.md #130 / #157: この行の鳴らす音の写像 (追従 → 移調)。
    pitch: impl Into<PitchMap<'p>>,
    state: &mut ClipRenderState<'_>,
) {
    let pitch: PitchMap<'p> = pitch.into();
    let tempo: BufferTempo = tempo.into();
    // 切れ目は、セルを撃つ frame とノートに揃えて、頭のテンポで決める。区間の中は、流れるとおりのテンポで進む。
    let bpf = beats_per_frame(tempo.head_bpm(), sample_rate);
    let n = frames as usize;
    for_each_segment(src, playhead_beats, bpf, frames, |seg| {
        let (a, b) = (seg.start_frame as usize, (seg.end_frame as usize).min(n));
        if a >= b || b > track_l.len() || b > track_r.len() {
            return;
        }
        #[allow(clippy::cast_possible_truncation)]
        let seg_frames = (b - a) as u32;
        let flowing = tempo.starting_at(seg.start_frame);
        // 切れ目は頭のテンポで決めてあるので、流れるとおりに進むとループの終わりを先に越える (テンポの上がる buffer の、すぐ次に
        // 切れ目のある区間も)。
        let past_loop = match phase_at_frame(src, seg.start_frame) {
            RowPhase::Cell { cell_start_beat, loop_len, looping: true, .. } => {
                seg.beat + flowing.beats(f64::from(seg_frames), sample_rate) > cell_start_beat + loop_len
            }
            _ => false,
        };
        // r.md #157: セルのコードは曲の playhead の位置で引く (`collect_row_midi` と同じ)。
        let song_beat_offset = segment_offset(src, seg, playhead_beats, bpf);
        let seg_pitch = match seg.cell_clip_id {
            0 => pitch,
            _ => pitch.for_cell(song_beat_offset),
        };
        render_audio_events(
            renderer,
            track_idx,
            RowSource { cell_clip_id: seg.cell_clip_id, song_beat_offset },
            &mut track_l[a..b],
            &mut track_r[a..b],
            // アレンジの拍は、曲の拍そのもの。
            if seg.cell_clip_id == 0 { playhead_beats + tempo.beats(f64::from(seg.start_frame), sample_rate) } else { seg.beat },
            // 切れ目で終わるセルの区間は、切れ目を決めたのと同じ頭のテンポで進む (クリップの終わりが切れ目とずれると、間が無音になる)。
            if seg.cell_clip_id != 0 && (b < n || past_loop) { tempo.head_bpm().into() } else { flowing },
            sample_rate,
            seg_frames,
            seg_pitch,
            &mut ClipRenderState {
                repitch_accum: state.repitch_accum,
                engines: state.engines,
                event_l: state.event_l,
                event_r: state.event_r,
                render_seq: state.render_seq,
                after_instrument: state.after_instrument.as_mut().map(|(l, r)| (&mut l[a..b], &mut r[a..b])),
            },
        );
    });
}

/// 区間 `seg` の「曲の拍 − 実効拍」([`super::RowPhase::song_beat_offset`])。
fn segment_offset(src: RowTimeSource, seg: super::RowSegment, playhead_beats: f64, bpf: f64) -> f64 {
    phase_at_frame(src, seg.start_frame).song_beat_offset(playhead_beats + f64::from(seg.start_frame) * bpf, seg.beat)
}

/// 鳴っている note を `at` frame で全部止める (区間の切れ目の始末)。
///
/// Off は note-on で振った voice id と送った鍵盤を運ぶ (CLAP / VST3 は id 一致で voice を探す。
/// `process_track_owned` の `pending_offs` と同じ約束)。 RT 安全: `out` を再確保しない — 容量を超えて積めない
/// Off の発音は台帳に残し、次の窓の突き合わせが止める (捨てると Off が二度と出ず鳴りっぱなしになる)。
fn flush_active(out: &mut Vec<TimedNoteEvent>, active_notes: &mut NoteLedger, at: u32) {
    active_notes.release_all(|s| {
        if out.len() >= out.capacity() {
            return false;
        }
        out.push(TimedNoteEvent {
            time: at,
            event: crate::sequencer::NoteTransition::Off { note_id: s.voice_id, key: s.key },
        });
        true
    });
}

/// オートメーションレーン行の値。
///
/// - `Arranger`: 従来どおり `lane.clips` を song 拍で引く
/// - `Silent`  : レーン既定値 (Q11 — セルの無い列を撃つとここへ戻る)
/// - `Cell`    : そのセルの [`common::model::AutomationClip`] を実効拍で引く
///
/// clip / セルは lane の索引 ([`LaneView`]) で引く (毎サンプル呼ばれるので clip 列を舐めない)。
#[must_use]
pub fn lane_value(
    view: LaneView<'_>,
    clip_contents: &HashMap<ContentId, ClipContent>,
    phase: RowPhase,
    beat: f64,
) -> f64 {
    read_lane(&mut LaneReader::new(view.lane, clip_contents), view, phase, beat)
}

/// [`lane_value`] を buffer の中で続けて引く形。`reader` は `view` のレーンのもの (呼ぶ側が buffer ごとに作る)。
#[inline]
pub fn read_lane(reader: &mut LaneReader<'_>, view: LaneView<'_>, phase: RowPhase, beat: f64) -> f64 {
    read_curve(reader, view, phase, beat).unwrap_or(view.lane.default_value)
}

/// [`read_lane`] の、レーンの既定値になる所 (クリップの外・止まった行) を `None` で返す版。
#[inline]
pub fn read_curve(reader: &mut LaneReader<'_>, view: LaneView<'_>, phase: RowPhase, beat: f64) -> Option<f64> {
    let (clip, beat) = match phase {
        RowPhase::Arranger => (view.arrangement_clip(beat), beat),
        RowPhase::Silent | RowPhase::Recording { .. } => (None, beat),
        // セルは、行の実効拍で引く。
        RowPhase::Cell { clip_id, .. } => match phase.effective_beat(beat) {
            Some(eff) => (view.cell(clip_id).map(|c| &c.clip).filter(|c| c.covers(eff)), eff),
            None => (None, beat),
        },
    };
    reader.curve(clip, beat)
}

/// 1 buffer の `frame` 番目に効いている供給元 (切り替えの前後で分かれる)。
#[must_use]
pub fn phase_at_frame(src: RowTimeSource, frame: u32) -> RowPhase {
    if frame < src.switch_frame { src.head } else { src.tail }
}

/// 行の供給元を、プロセス境界を渡る形 ([`common::process_data::RowTransport`]) へ写す。
///
/// **写像だけで、位相の式は書かない** — 実効拍は [`RowPhase::effective_beat`] が
/// 唯一の定義。値は `src` の buffer の `frame` サンプル目のもの (plugin へ渡す transport は
/// 1 buffer 1 値)。`playhead_beats` はそこの song 拍。
///
/// 無音の行 (`Silent` / ワンショットの終端) は `silent = 1` を立てつつ拍は
/// **song のもの**を残す。行が黙ってもエフェクトのテンポ同期は走り続けるべきで、
/// 拍を 0 に落とすとディレイのグリッドが飛ぶ。
#[must_use]
pub fn row_transport(
    src: RowTimeSource,
    frame: u32,
    playhead_beats: f64,
) -> common::process_data::RowTransport {
    use common::process_data::{ARRANGER_CELL_ID, RowTransport};

    let phase = phase_at_frame(src, frame);
    // 撃つ前の拍 = 遅れのある所の、鳴り始めへ向かう間。セルの頭からまっすぐ手前へ。
    let before_launch = || match phase {
        RowPhase::Cell { launch_beat, cell_start_beat, .. } if playhead_beats < launch_beat => {
            Some(cell_start_beat + (playhead_beats - launch_beat))
        }
        _ => None,
    };
    let Some(pos_beats) = phase.effective_beat(playhead_beats).or_else(before_launch) else {
        // 無音の行。拍は song のものを残し、ループも曲のもの (= 呼び側が
        // `pd.loop_*` を使う) に任せる。
        return RowTransport {
            pos_beats: playhead_beats,
            cell_clip_id: ARRANGER_CELL_ID,
            silent: 1,
            ..RowTransport::default()
        };
    };
    // ループするセルだけが自前のループ区間を持つ。ワンショットとアレンジは
    // `0.0 / 0.0` (= 自前のループ無し)。
    let (loop_start_beats, loop_end_beats) = match phase {
        RowPhase::Cell { cell_start_beat, loop_len, looping: true, .. }
            if super::is_positive(loop_len) =>
        {
            (cell_start_beat, cell_start_beat + loop_len)
        }
        _ => (0.0, 0.0),
    };
    RowTransport {
        pos_beats,
        loop_start_beats,
        loop_end_beats,
        cell_clip_id: phase.cell_clip_id().unwrap_or(ARRANGER_CELL_ID),
        silent: 0,
        _pad: [0; 3],
    }
}

fn beats_per_frame(current_bpm: f32, sample_rate: u32) -> f64 {
    if sample_rate == 0 || current_bpm <= 0.0 {
        return 0.0;
    }
    f64::from(current_bpm) / (60.0 * f64::from(sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::{RowKey, RowTimeSource};
    use common::model::{
        AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget, Clip,
        LaunchSettings, MidiContent, Note, SessionAutomationClip, SessionClip, Track, TrackBuiltinParam,
    };

    /// r.md #87: 行の供給元 → `ProcessData::row` の写像。plugin host (VOICEVOX の
    /// 連続再生 / CLAP・VST3 の transport) はこの 3 状態しか見ないので、ここが
    /// 崩れると「合成済みなのにセルが鳴らない」「停止した行のアレンジが鳴り止まない」
    /// という静かな壊れ方をする。
    #[test]
    fn 行の供給元は拍とセル_id_と無音フラグへ写る() {
        let key = RowKey::track(1);
        // アレンジ: song 拍そのまま / セル無し / 自前のループ無し。
        let r = row_transport(RowTimeSource::uniform(key, RowPhase::Arranger), 0, 12.5);
        assert_eq!(r.pos_beats, 12.5);
        assert!(r.is_arrangement() && !r.is_silent() && !r.has_loop());

        // 4 拍のループするセルを拍 8 で撃ち、いま拍 10.5 → セル内 2.5 拍。
        let cell = RowPhase::Cell {
            clip_id: 7,
            launch_beat: 8.0,
            loop_len: 4.0,
            cell_start_beat: 0.0,
            looping: true,
        };
        let r = row_transport(RowTimeSource::uniform(key, cell), 0, 10.5);
        assert!((r.pos_beats - 2.5).abs() < 1e-9, "{}", r.pos_beats);
        assert_eq!(r.cell_clip_id, 7);
        assert!(!r.is_silent());
        // ループ区間は**セルの窓**であって曲のループではない。
        assert_eq!((r.loop_start_beats, r.loop_end_beats), (0.0, 4.0));

        // ワンショットは自前のループを名乗らない。
        let one_shot = RowPhase::Cell {
            clip_id: 7,
            launch_beat: 8.0,
            loop_len: 4.0,
            cell_start_beat: 0.0,
            looping: false,
        };
        let r = row_transport(RowTimeSource::uniform(key, one_shot), 0, 10.5);
        assert!(!r.has_loop());
        // 終端を越えたら無音 (拍は song のまま = エフェクトのグリッドを飛ばさない)。
        let r = row_transport(RowTimeSource::uniform(key, one_shot), 0, 13.0);
        assert!(r.is_silent() && r.is_arrangement());
        assert_eq!(r.pos_beats, 13.0);

        // Stop Clips / 空セルのシーン。
        let r = row_transport(RowTimeSource::uniform(key, RowPhase::Silent), 0, 4.0);
        assert!(r.is_silent());
    }

    /// 4 拍のセル 1 つを持つ track 1 本。セルの content には拍 0 と 2 に note。
    fn song_with_cell() -> Song {
        let mut song = Song { bpm: 120.0, ..Song::default() };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![
                    Note { id: 1, start_beat: 0.0, duration_beats: 0.5, pitch: 60, ..Note::default() },
                    Note { id: 2, start_beat: 2.0, duration_beats: 0.5, pitch: 64, ..Note::default() },
                ],
                next_note_id: 3,
                ..Default::default()
            }),
        );
        let mut track = Track { id: 1, next_clip_id: 10, ..Track::default() };
        track.session_clips.push(SessionClip {
            scene_id: 1,
            clip: Clip {
                id: 5,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cid,
                ..Clip::default()
            },
            launch: LaunchSettings::default(),
        });
        song.tracks.push(track);
        song.push_scene();
        song.tracks[0].session_clips[0].scene_id = song.scenes[0].id;
        song
    }

    fn cell_phase(launch_beat: f64) -> RowPhase {
        RowPhase::Cell {
            clip_id: 5,
            launch_beat,
            loop_len: 4.0,
            cell_start_beat: 0.0,
            looping: true,
        }
    }

    /// ループ端を跨ぐ buffer で、セル頭の note がその buffer の **途中で** 鳴ること。
    /// (「巻き戻したのに note が出ない」= 分割していない、を検出する)
    #[test]
    fn ループを跨ぐ_buffer_でセル頭の_note_が出る() {
        let song = song_with_cell();
        // 120 BPM / 48 kHz → 1 拍 = 24,000 sample。512 frame = 0.02133 拍。
        // playhead 3.99 の buffer は 3.99..4.0113 で、4 拍セルのループ端 (4.0) を跨ぐ。
        let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(0.0));
        let mut out = Vec::with_capacity(256);
        let mut active = NoteLedger::default();
        collect_row_midi(Some(&song), &SongIndex::build(&song), 0,src, 48_000, 3.99, 120.0, 512, 0, None, &mut out, &mut active);

        let ons: Vec<u32> = out
            .iter()
            .filter(|e| matches!(e.event, crate::sequencer::NoteTransition::On { key: 60, .. }))
            .map(|e| e.time)
            .collect();
        assert_eq!(ons.len(), 1, "セル頭の note が 1 回だけ鳴る: {out:?}");
        // 拍 4.0 = buffer 先頭から 0.01 拍 = 240 sample。
        assert!((239..=241).contains(&ons[0]), "巻き戻し位置がずれている: {}", ons[0]);
        // 拍 2.0 の note (pitch 64) はこの窓に入らない。
        assert!(
            !out.iter().any(|e| matches!(
                e.event,
                crate::sequencer::NoteTransition::On { key: 64, .. }
            )),
            "窓の外の note が鳴った: {out:?}"
        );
    }

    /// 周の終わりが buffer の頭に来ても、セルいっぱいの長さの note は毎周ちょうどの frame で止まり、鳴り直す。再生位置は
    /// engine と同じく buffer ごとに足していく。
    #[test]
    fn 周の終わりが_buffer_の頭でもセル全長の_note_は毎周鳴り直す() {
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        let note = Note { id: 1, start_beat: 0.0, duration_beats: 4.0, pitch: 60, ..Note::default() };
        song.clip_contents.insert(cid, ClipContent::Midi(MidiContent { notes: vec![note], next_note_id: 2, ..Default::default() }));
        let index = SongIndex::build(&song);
        let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(0.0));
        let mut active = NoteLedger::default();
        let (mut beat, mut got) = (0.0, Vec::new());
        // 1 周 = 96,000 frame = 375 buffer。
        for block in 0..375 * 8 + 1_u32 {
            let mut out = Vec::with_capacity(256);
            collect_row_midi(Some(&song), &index, 0, src, 48_000, beat, 120.0, 256, 0, None, &mut out, &mut active);
            got.extend(out.iter().map(|e| (block * 256 + e.time, matches!(e.event, crate::sequencer::NoteTransition::On { .. }))));
            beat += 256.0 * beats_per_frame(120.0, 48_000);
        }
        let want: Vec<(u32, bool)> = std::iter::once((0, true)).chain((1..=8).flat_map(|lap| [(lap * 96_000, false), (lap * 96_000, true)])).collect();
        assert_eq!(got, want);
    }

    /// **セルいっぱいの長さの note** (4 拍セルに 0..4 の note) が鳴り、
    /// ループ端でちゃんと Off → On が出る。
    #[test]
    fn セル全長の_note_が鳴りループ端で撃ち直される() {
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![Note {
                    id: 1,
                    start_beat: 0.0,
                    duration_beats: 4.0,
                    pitch: 60,
                    ..Note::default()
                }],
                next_note_id: 2,
                ..Default::default()
            }),
        );
        let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(0.0));
        // 撃った直後の buffer: On が出る。
        let mut out = Vec::with_capacity(256);
        let mut active = NoteLedger::default();
        collect_row_midi(Some(&song), &SongIndex::build(&song), 0,src, 48_000, 0.0, 120.0, 512, 0, None, &mut out, &mut active);
        assert!(
            out.iter().any(|e| matches!(
                e.event,
                crate::sequencer::NoteTransition::On { key: 60, .. }
            )),
            "セル全長の note が鳴らない: {out:?}"
        );
        // ループ端を跨ぐ buffer: Off と次の周の On が両方出る。
        let mut out = Vec::with_capacity(256);
        collect_row_midi(Some(&song), &SongIndex::build(&song), 0,src, 48_000, 3.99, 120.0, 512, 0, None, &mut out, &mut active);
        assert!(
            out.iter().any(|e| matches!(
                e.event,
                crate::sequencer::NoteTransition::Off { key: 60, .. }
            )),
            "ループ端で Off が出ない (= 鳴りっぱなし): {out:?}"
        );
        assert!(
            out.iter().any(|e| matches!(
                e.event,
                crate::sequencer::NoteTransition::On { key: 60, .. }
            )),
            "次の周の On が出ない: {out:?}"
        );
    }

    /// **frame グリッドに乗らない発火拍でも、セル頭の note が毎周鳴る。**
    /// 区間の開始拍は frame 境界の切り上げのぶん原点をわずかに越えるので、
    /// 吸着 (`snap_to_cell_origin`) が無いと content 拍 0 の note が
    /// 「撃った瞬間」も「2 周目以降」も丸ごと落ちる (キックが消える)。
    #[test]
    fn 発火拍が_frame_境界に乗らなくてもセル頭の_note_が毎周鳴る() {
        let song = song_with_cell();
        // 4 拍のセルを **中途半端な拍**で撃つ。
        let launch = 1.234_567;
        let src = RowTimeSource::uniform(RowKey::track(1), {
            RowPhase::Cell {
                clip_id: 5,
                launch_beat: launch,
                loop_len: 4.0,
                cell_start_beat: 0.0,
                looping: true,
            }
        });
        // 120 BPM / 48 kHz / 512 frame = 0.0213333… 拍。
        let bpf = 512.0 * 120.0 / (60.0 * 48_000.0);
        let index = SongIndex::build(&song);
        let mut active = NoteLedger::default();
        let mut ons = 0usize;
        let mut beat = launch;
        // 3 周ぶん (原点は 0 / 4 / 8 拍の 3 回) 刻む。11 拍で止めるのは、
        // 12 拍ちょうどまで回すと 4 周目の原点も窓に入るから。
        while beat < launch + 11.0 {
            let mut out = Vec::with_capacity(64);
            collect_row_midi(
                Some(&song), &index, 0, src, 48_000, beat, 120.0, 512, 0, None, &mut out, &mut active,
            );
            ons += out
                .iter()
                .filter(|e| {
                    matches!(e.event, crate::sequencer::NoteTransition::On { key: 60, .. })
                })
                .count();
            beat += bpf;
        }
        assert_eq!(ons, 3, "3 周ぶん刻んだらセル頭の note は 3 回鳴る");
    }

    /// r.md #163: セルの発音確率は **セルの周回ごとに** 振り直す (周の切れ目で台帳を空にする = 休みも忘れる)。
    /// 鳴らした周は必ず閉じる (On と Off が同じ数)。
    #[test]
    fn セルの発音確率は周回ごとに振り直す() {
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        song.clip_contents.get_mut(&cid).and_then(|c| c.notes_mut()).expect("Midi")[0].probability = 50;
        let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(0.0));
        let bpf = 512.0 * 120.0 / (60.0 * 48_000.0);
        let index = SongIndex::build(&song);
        let mut active = NoteLedger::default();
        let (mut ons, mut offs) = (0usize, 0usize);
        let loops = 100;
        let mut beat = 0.0;
        // 最後の周の note (拍 0..0.5) が閉じるところまで刻む。
        while beat < f64::from(loops - 1) * 4.0 + 1.0 {
            let mut out = Vec::with_capacity(64);
            collect_row_midi(Some(&song), &index, 0, src, 48_000, beat, 120.0, 512, 0, None, &mut out, &mut active);
            for e in &out {
                match e.event {
                    crate::sequencer::NoteTransition::On { key: 60, .. } => ons += 1,
                    crate::sequencer::NoteTransition::Off { key: 60, .. } => offs += 1,
                    _ => {}
                }
            }
            beat += bpf;
        }
        assert_eq!(ons, offs, "鳴らした周は必ず閉じる");
        assert!(ons > 20 && ons < loops as usize - 20, "周回ごとに振り直していない: {loops} 周で {ons} 回鳴った");
    }

    /// 区間の切れ目でバスが満杯なら、積めなかった Off の発音は台帳に残す (外すと Off が二度と出ず鳴りっぱなし)。
    /// 残った発音は次の窓の突き合わせが止める。
    #[test]
    fn 区間の切れ目で積めなかった_off_は台帳に残る() {
        let mut active = NoteLedger::default();
        active.note_on(1, 1, 60, 0).expect("空き");
        active.note_on(1, 2, 64, 0).expect("空き");
        let filler = TimedNoteEvent { time: 0, event: crate::sequencer::NoteTransition::Off { note_id: 0, key: 0 } };
        let mut out = Vec::with_capacity(4);
        while out.len() + 1 < out.capacity() {
            out.push(filler);
        }
        flush_active(&mut out, &mut active, 10);
        let offs: Vec<u8> = out[out.len() - 1..]
            .iter()
            .filter_map(|e| match e.event {
                crate::sequencer::NoteTransition::Off { key, .. } => Some(key),
                crate::sequencer::NoteTransition::On { .. } => None,
            })
            .collect();
        assert_eq!(offs.len(), 1, "空きは 1 つ");
        let rest: Vec<u8> = active.iter().map(|s| s.key).collect();
        assert_eq!(rest.len(), 1, "積めなかった 1 本は台帳に残る: {rest:?}");
        assert_ne!(rest[0], offs[0], "残ったのは Off を出していない方");
    }

    /// **供給元が buffer 先頭ちょうどで切り替わっても note-off が出る。**
    ///
    /// `switch_frame == 0` だと head の区間が 1 つも出ない (`emit_phase` の
    /// `from >= to`) ので、切れ目 flush の判定を「1 つ前の区間」だけに頼ると
    /// head で鳴っていた note の Off が二度と出ない (= 停止 / seek / ループ
    /// 巻き戻しまで鳴りっぱなし)。量子化 Off で行を撃つ / アレンジへ返すと、
    /// 発火拍は必ず buffer 先頭になるのでこの経路が常用される。
    #[test]
    fn buffer_先頭での供給元切替でも_note_off_が出る() {
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        // セル全長 (4 拍) の note = buffer を跨いで鳴り続ける音。
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![Note {
                    id: 1,
                    start_beat: 0.0,
                    duration_beats: 4.0,
                    pitch: 60,
                    ..Note::default()
                }],
                next_note_id: 2,
                ..Default::default()
            }),
        );
        let mut out = Vec::with_capacity(256);
        let mut active = NoteLedger::default();

        // 1 buffer 目: セルが鳴り出す。
        let playing = RowTimeSource::uniform(RowKey::track(1), cell_phase(0.0));
        collect_row_midi(Some(&song), &SongIndex::build(&song), 0,playing, 48_000, 0.0, 120.0, 512, 0, None, &mut out, &mut active);
        assert_eq!(active.len(), 1, "セルの note が鳴っていない: {out:?}");
        assert_eq!(active.iter().next().map(|s| s.key), Some(60), "セルの note が鳴っていない: {out:?}");

        // 2 buffer 目: 先頭ちょうどでアレンジへ返す (`switch_frame == 0`)。
        out.clear();
        let switch = RowTimeSource {
            key: RowKey::track(1),
            head: cell_phase(0.0),
            tail: RowPhase::Arranger,
            switch_frame: 0,
        };
        collect_row_midi(Some(&song), &SongIndex::build(&song), 0,switch, 48_000, 2.0, 120.0, 512, 0, None, &mut out, &mut active);
        let offs: Vec<u32> = out
            .iter()
            .filter(|e| {
                matches!(e.event, crate::sequencer::NoteTransition::Off { key: 60, .. })
            })
            .map(|e| e.time)
            .collect();
        assert_eq!(offs.as_slice(), &[0], "切り替えの瞬間に Off が出ない: {out:?}");
        assert!(active.is_empty(), "鳴っている note が残った: {active:?}");
    }

    /// セルの拍 `starts` に C の 3 和音 (60 64 67、0.5 拍) を並べた content。
    fn triads_at(starts: &[f64]) -> MidiContent {
        let notes: Vec<Note> = starts
            .iter()
            .flat_map(|&s| [60u8, 64, 67].map(|pitch| (s, pitch)))
            .zip(1u32..)
            .map(|((s, pitch), id)| Note { id, start_beat: s, duration_beats: 0.5, pitch, ..Note::default() })
            .collect();
        let next_note_id = u32::try_from(notes.len()).unwrap_or(0) + 1;
        MidiContent { notes, next_note_id, ..Default::default() }
    }

    /// r.md #157: セルのノートは、撃ったときの **曲の playhead の位置** のコードに追従する (セルの拍ではない)。
    /// 拍 8 で撃ったセルの頭の C の和音は曲の拍 8 の Am で G → A に、セルの拍 2 の和音は曲の拍 10 の F で E → F /
    /// G → A に寄る (r.md #159: 和音のパートは自分の和音から帯のコードへ。セルの拍 0 には箱が無いので、セルの拍で
    /// 引けば書いた音のまま)。
    #[test]
    fn セルのノートは曲の_playhead_の位置のコードに追従する() {
        use common::model::{Chord, ChordEvent, ChordFollow, ChordKind};
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        song.clip_contents.insert(cid, ClipContent::Midi(triads_at(&[0.0, 2.0])));
        song.tracks[0].follow_chords = ChordFollow::Narrow;
        for (start, root, kind) in [(8.0, 9, ChordKind::Minor), (10.0, 5, ChordKind::Major)] {
            song.place_chord(ChordEvent::new(start, 2.0, Chord::new(root, kind)));
        }
        let index = SongIndex::build(&song);
        let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(8.0));
        let bpf = 512.0 * 120.0 / (60.0 * 48_000.0);
        let mut active = NoteLedger::default();
        let mut ons: Vec<u8> = Vec::new();
        let mut beat = 8.0_f64;
        while beat < 10.5 {
            let mut out = Vec::with_capacity(256);
            let pitch = crate::pitch_map::PitchMap::for_track(&song, &index, 0, 0);
            collect_row_midi(Some(&song), &index, 0, src, 48_000, beat, 120.0, 512, pitch, None, &mut out, &mut active);
            ons.extend(out.iter().filter_map(|e| match e.event {
                crate::sequencer::NoteTransition::On { key, .. } => Some(key),
                crate::sequencer::NoteTransition::Off { .. } => None,
            }));
            beat += bpf;
        }
        // 同じ拍の On の並びは決まっていないので、和音ごとに並べ替えて比べる。
        let chords: Vec<Vec<u8>> = ons
            .chunks(3)
            .map(|c| {
                let mut c = c.to_vec();
                c.sort_unstable();
                c
            })
            .collect();
        assert_eq!(chords, vec![vec![60, 64, 69], vec![60, 65, 69]]);
    }

    /// r.md #159: セルはクリップの記録 (置いた時点のコード) を読まない — 曲の位置を持たないので「どの箱の下で置いたか」が
    /// 無い。アレンジで書き換えを経験したクリップをセルへ運んで、記録と同じ系統の箱の下で撃っても、旋律は書いた音のまま。
    #[test]
    fn セルはクリップの記録を読まない() {
        use common::model::{Chord, ChordEvent, ChordFollow, ChordKind, NoteChordBasis};
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        let melody = Note { id: 1, start_beat: 0.0, duration_beats: 1.0, pitch: 64, ..Note::default() };
        song.clip_contents.insert(cid, ClipContent::Midi(MidiContent { notes: vec![melody], next_note_id: 2, ..Default::default() }));
        song.tracks[0].follow_chords = ChordFollow::Parallel;
        let id = song.place_chord(ChordEvent::new(8.0, 4.0, Chord::new(2, ChordKind::Major))).expect("box");
        let lineage = song.chord_by_id(id).expect("box").lineage;
        song.tracks[0].session_clips[0].clip.chord_basis.notes =
            vec![NoteChordBasis { note_id: 1, lineage, chord: Chord::new(0, ChordKind::Major) }];
        let index = SongIndex::build(&song);
        let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(8.0));
        let mut active = NoteLedger::default();
        let mut out = Vec::with_capacity(256);
        let pitch = crate::pitch_map::PitchMap::for_track(&song, &index, 0, 0);
        collect_row_midi(Some(&song), &index, 0, src, 48_000, 8.0, 120.0, 512, pitch, None, &mut out, &mut active);
        let ons: Vec<u8> = out
            .iter()
            .filter_map(|e| match e.event {
                crate::sequencer::NoteTransition::On { key, .. } => Some(key),
                crate::sequencer::NoteTransition::Off { .. } => None,
            })
            .collect();
        assert_eq!(ons, vec![64], "記録 (C → D なら 66) を読まない");
    }

    /// r.md #157: 3 連符の量子化で撃ったセル (発火拍が 2/3 拍の端数を持つ) でも、コードの箱の境界ちょうどに始まる
    /// ノートは 1 回だけ鳴る。コードを引く拍を buffer ごとの「曲の拍 − 実効拍」から作っていたときは、引き算の丸めで
    /// 箱の境界の前後を行き来し、伸びている間に鳴り直していた (20 回のはずが 21 / 43 / 113 回)。
    /// 境界ちょうどのノートは、拍の丸めで境界の手前に出ても、その境界から始まる箱を引く (`Song::chord_at_onset`)。
    #[test]
    fn 端数の拍で撃ったセルの境界ちょうどのノートは鳴り直さない() {
        use common::model::{Chord, ChordEvent, ChordFollow, ChordKind};
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        // r.md #159: 追従するのは和音のパート (自分の和音から帯のコードへ) なので、C の 3 和音を並べる。
        let starts: Vec<f64> = (0..4).map(|j| f64::from(j) + 1.0 / 3.0).collect();
        song.clip_contents.insert(cid, ClipContent::Midi(triads_at(&starts)));
        song.tracks[0].follow_chords = ChordFollow::Parallel;
        for b in 0..160u32 {
            let root = if b % 2 == 0 { 0 } else { 2 };
            song.place_chord(ChordEvent::new(f64::from(b), 1.0, Chord::new(root, ChordKind::Major)));
        }
        let index = SongIndex::build(&song);
        let bpf = 512.0 * 120.0 / (60.0 * 48_000.0);
        let mut report = Vec::new();
        for launch in [2.0 / 3.0, 8.0 / 3.0, 14.0 / 3.0, 20.0 / 3.0, 26.0 / 3.0, 2.0 / 3.0 + 40.0, 2.0 / 3.0 + 100.0] {
            let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(launch));
            let mut active = NoteLedger::default();
            let mut ons: Vec<u8> = Vec::new();
            let mut beat = launch;
            while beat < launch + 20.0 - 1e-9 {
                let mut out = Vec::with_capacity(256);
                let pitch = crate::pitch_map::PitchMap::for_track(&song, &index, 0, 0);
                collect_row_midi(Some(&song), &index, 0, src, 48_000, beat, 120.0, 512, pitch, None, &mut out, &mut active);
                ons.extend(out.iter().filter_map(|e| match e.event {
                    crate::sequencer::NoteTransition::On { key, .. } => Some(key),
                    crate::sequencer::NoteTransition::Off { .. } => None,
                }));
                beat += bpf;
            }
            // 20 個の和音が 1 回ずつ。和音 i は拍 `launch + 1/3 + i` (整数) の箱ちょうどに始まり、その箱のコード
            // (偶数拍 = C でそのまま / 奇数拍 = D で +2) で鳴る。同じ拍の On の並びは決まっていないので和音ごとに並べ替える。
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let first_box = (launch + 1.0 / 3.0).round() as u32;
            let want: Vec<Vec<u8>> =
                (0..20).map(|i| if (first_box + i).is_multiple_of(2) { vec![60, 64, 67] } else { vec![62, 66, 69] }).collect();
            let got: Vec<Vec<u8>> = ons
                .chunks(3)
                .map(|c| {
                    let mut c = c.to_vec();
                    c.sort_unstable();
                    c
                })
                .collect();
            report.push((launch, got == want, ons));
        }
        assert!(report.iter().all(|r| r.1), "撃った拍ごとの鍵盤 (各ノート 1 回): {report:?}");
    }

    /// r.md #132 が引き継いだ欠陥 (ランチャー側): 撃ったセルで鳴っている note を再生中に E で割ると、前半の片の
    /// Off はもう窓を過ぎていて出ず、後ろの片は chase で同じ鍵盤をもう一度 On していた。今は割った次の区間の
    /// 先頭で前半の片を止めて後ろの片を鳴らし、セルのループ端を跨いでも鳴っている数と On / Off の差が合う。
    /// 移調 (r.md #130) が掛かっていても、止めるのは台帳の鍵盤。
    #[test]
    fn セルで鳴っている_note_を再生中に割っても鳴り残らない() {
        let mut song = song_with_cell();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![Note { id: 1, start_beat: 0.0, duration_beats: 4.0, pitch: 60, ..Note::default() }],
                next_note_id: 2,
                ..Default::default()
            }),
        );
        let src = RowTimeSource::uniform(RowKey::track(1), cell_phase(0.0));
        let bpf = 512.0 * 120.0 / (60.0 * 48_000.0);
        let mut active = NoteLedger::default();
        let (mut ons, mut offs) = (0usize, 0usize);
        let mut split_done = false;
        let mut beat = 0.0_f64;
        // ループ端 (4 拍) を越えて 2 周目の頭まで。
        while beat < 4.5 {
            let split_now = !split_done && beat >= 2.0;
            if split_now {
                let Some(ClipContent::Midi(m)) = song.clip_contents.get_mut(&cid) else { panic!("Midi") };
                assert_eq!(m.split_notes(|_| vec![1.0], 0.0).len(), 1);
                split_done = true;
            }
            let mut out = Vec::with_capacity(256);
            collect_row_midi(Some(&song), &SongIndex::build(&song), 0, src, 48_000, beat, 120.0, 512, 2, None, &mut out, &mut active);
            let trans: Vec<(u32, bool, u8)> = out
                .iter()
                .map(|e| match e.event {
                    crate::sequencer::NoteTransition::On { key, .. } => (e.time, true, key),
                    crate::sequencer::NoteTransition::Off { key, .. } => (e.time, false, key),
                })
                .collect();
            if split_now {
                assert_eq!(trans, vec![(0, false, 62), (0, true, 62)], "割った次の区間で前半を止めて後ろを鳴らす");
            }
            assert!(active.len() <= 1, "同じ鍵盤が二重に鳴っている: {active:?}");
            ons += trans.iter().filter(|t| t.1).count();
            offs += trans.iter().filter(|t| !t.1).count();
            beat += bpf;
        }
        assert!(split_done);
        // 元の発音 / 後ろの片 / 2 周目の頭の片 (1 拍) の 3 回鳴り、2 周目の片だけが鳴っている。
        assert_eq!(ons, 3, "{active:?}");
        assert_eq!(ons - offs, active.len(), "On と Off の差が鳴っている数と合わない");
        assert_eq!(active.iter().map(|s| s.key).collect::<Vec<_>>(), vec![62]);
    }

    /// アレンジ行はセルを 1 つも見ない (= 供給元の切り替えが効いている)。
    #[test]
    fn アレンジ行はセルの_note_を出さない() {
        let song = song_with_cell();
        let src = RowTimeSource::uniform(RowKey::track(1), RowPhase::Arranger);
        let mut out = Vec::with_capacity(256);
        let mut active = NoteLedger::default();
        collect_row_midi(Some(&song), &SongIndex::build(&song), 0,src, 48_000, 0.0, 120.0, 512, 0, None, &mut out, &mut active);
        assert!(out.is_empty(), "アレンジには clip が無いのに鳴った: {out:?}");
    }

    #[test]
    fn 停止した行は何も鳴らさない() {
        let song = song_with_cell();
        let src = RowTimeSource::uniform(RowKey::track(1), RowPhase::Silent);
        let mut out = Vec::with_capacity(256);
        let mut active = NoteLedger::default();
        collect_row_midi(Some(&song), &SongIndex::build(&song), 0,src, 48_000, 0.0, 120.0, 512, 0, None, &mut out, &mut active);
        assert!(out.is_empty());
    }

    /// レーン行: セルが鳴っていればそのカーブ、停止していれば既定値。
    #[test]
    fn レーン行はセルのカーブと既定値を切り替える() {
        let mut song = Song { bpm: 120.0, ..Song::default() };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Automation(AutomationContent {
                next_point_id: 3,
                points: vec![
                    AutomationPoint { id: 1, time_beat: 0.0, value: 0.0, curve: AutomationCurve::Linear },
                    AutomationPoint { id: 2, time_beat: 4.0, value: 1.0, curve: AutomationCurve::Linear },
                ],
            }),
        );
        let mut lane = AutomationLane::new(
            AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan),
            0.42,
        );
        lane.id = 1;
        lane.session_clips.push(SessionAutomationClip {
            scene_id: 1,
            clip: AutomationClip {
                id: 3,
                name: String::new(),
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cid,
                content_offset_beats: 0.0,
                color: None,
            },
            launch: LaunchSettings::default(),
        });
        song.tracks.push(Track { id: 1, automation_lanes: vec![lane], ..Track::default() });
        let index = SongIndex::build(&song);
        let lane = index.track_store(&song, 0).lane(0).expect("lane 0");

        let phase = RowPhase::Cell {
            clip_id: 3,
            launch_beat: 8.0,
            loop_len: 4.0,
            cell_start_beat: 0.0,
            looping: true,
        };
        // 撃ってから 2 拍 = カーブの中央 = 0.5。
        let v = lane_value(lane, &song.clip_contents, phase, 10.0);
        assert!((v - 0.5).abs() < 1e-9, "{v}");
        // ループして 1 周した先も同じ (位相が戻る)。
        let v2 = lane_value(lane, &song.clip_contents, phase, 14.0);
        assert!((v2 - 0.5).abs() < 1e-9, "{v2}");
        // 停止した行は既定値。
        assert_eq!(lane_value(lane, &song.clip_contents, RowPhase::Silent, 10.0), 0.42);
        // アレンジ行は arrangement 側の clip (無い) → 既定値。
        assert_eq!(lane_value(lane, &song.clip_contents, RowPhase::Arranger, 10.0), 0.42);
    }

    /// Q9 / §2.5 の前提を **描いた結果**で確かめる: 同じプロジェクトを同じ起点から
    /// 2 回走らせたら、出てくる MIDI イベント列が完全に一致すること。
    ///
    /// 走らせるのは `LauncherRuntime`(予約 / フォローアクションの抽選) →
    /// 区間分割 → `collect_events_for_buffer` の **書き出しが通るのと同じ経路**。
    /// 抽選が走行状態や壁時計に依存していたらここで落ちる。
    #[test]
    fn 同じ起点から二度描くと同じイベント列になる() {
        use crate::launcher::runtime::{BufferSpan, LauncherRuntime};
        use common::model::{FollowAction, FollowActionKind, LaunchQuantize, RowPlayback};

        let mut song = song_with_cell();
        // 2 つ目の列とセルを足し、両方に「50% で Any / 50% で Next」を付ける。
        let scene2 = song.push_scene();
        let cid = song.tracks[0].session_clips[0].clip.content_id;
        song.tracks[0].session_clips.push(SessionClip {
            scene_id: scene2,
            clip: Clip {
                id: 6,
                start_beat: 0.0,
                length_beats: 2.0,
                content_id: cid,
                ..Clip::default()
            },
            launch: LaunchSettings::default(),
        });
        for c in &mut song.tracks[0].session_clips {
            c.launch.follow = FollowAction {
                enabled: true,
                a: FollowActionKind::Any,
                b: FollowActionKind::Next,
                chance_a: 50,
                ..FollowAction::default()
            };
        }
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 5 };
        let _ = scene2;

        let index = SongIndex::build(&song);
        let render_once = || {
            let mut rt = LauncherRuntime::for_song(&song);
            let mut trace: Vec<(usize, u32, u8, bool)> = Vec::new();
            let mut out = Vec::with_capacity(256);
            let mut active = NoteLedger::default();
            let mut beat = 0.0_f64;
            for buf in 0..400usize {
                let span = BufferSpan::new(beat, 120.0, 48_000, 512);
                rt.update(&song, &index, span, LaunchQuantize::Off, true);
                out.clear();
                active.clear();
                collect_row_midi(
                    Some(&song),
                    &index,
                    0,
                    rt.rows().track_row(0),
                    48_000,
                    beat,
                    120.0,
                    512,
                    0,
                    None, &mut out,
                    &mut active,
                );
                for e in &out {
                    let (key, on) = match e.event {
                        crate::sequencer::NoteTransition::On { key, .. } => (key, true),
                        crate::sequencer::NoteTransition::Off { key, .. } => (key, false),
                    };
                    trace.push((buf, e.time, key, on));
                }
                beat += 512.0 * 120.0 / (60.0 * 48_000.0);
            }
            trace
        };

        let a = render_once();
        let b = render_once();
        assert_eq!(a, b, "同じ起点から 2 回描いて違う = 書き出しが再現しない");
        assert!(!a.is_empty(), "1 音も鳴っていない (テストが何も検証していない)");
    }
}

/// RT 無確保検査 (`make test-rt`) 用の Song ビルダー。
#[cfg(all(test, feature = "rt-assert"))]
mod tests_support {
    use common::model::{
        Clip, FollowAction, FollowActionKind, LaunchSettings, MidiContent, Note, SessionClip,
        Track,
    };

    use super::{ClipContent, Song};

    /// 1 トラック / 2 列。両セルに「クリップ終端で次の列へ」を付けてあるので、
    /// 走らせるだけでフォローアクションの遷移とループ端を何度も通る。
    #[must_use]
    pub fn rt_song() -> Song {
        let mut song = Song { bpm: 120.0, project_id: 1, ..Song::default() };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![
                    Note { id: 1, start_beat: 0.0, duration_beats: 2.0, pitch: 60, ..Note::default() },
                    Note { id: 2, start_beat: 2.0, duration_beats: 2.0, pitch: 64, ..Note::default() },
                ],
                next_note_id: 3,
                ..Default::default()
            }),
        );
        let s1 = song.push_scene();
        let s2 = song.push_scene();
        let mut track = Track { id: 1, next_clip_id: 100, ..Track::default() };
        for (id, scene_id, len) in [(10u32, s1, 4.0), (11, s2, 2.0)] {
            track.session_clips.push(SessionClip {
                scene_id,
                clip: Clip {
                    id,
                    start_beat: 0.0,
                    length_beats: len,
                    content_id: cid,
                    ..Clip::default()
                },
                launch: LaunchSettings {
                    follow: FollowAction {
                        enabled: true,
                        a: FollowActionKind::Next,
                        chance_a: 100,
                        ..FollowAction::default()
                    },
                    ..LaunchSettings::default()
                },
            });
        }
        song.tracks.push(track);
        song
    }
}

/// **ランチャーの RT 経路が 1 バイトも確保しないこと** (`make test-rt`)。
///
/// `launcher/mod.rs` の RT 規約はこの検査があって初めて主張になる。包むのは
/// audio callback がこの順で通る 4 本すべて — 走行状態の解決 ([`LauncherRuntime::update`])、
/// GUI への publish、MIDI の収集、オーディオの描画。
#[cfg(all(test, feature = "rt-assert"))]
mod rt_assert_tests {
    use super::tests_support::*;
    use super::*;
    use crate::audio_clip_renderer::{AudioClipRenderer, ClipRenderState};
    use crate::launcher::runtime::{BufferSpan, LaunchRequest, LauncherRuntime};
    use crate::launcher::{RowKey, RowSourceTable};
    use common::model::LaunchQuantize;

    #[test]
    fn ランチャーの_rt_経路は確保しない() {
        let song = rt_song();
        // 器は曲が要る分を off-RT で確保する (live では song と同じ便で届く)。
        let mut rt = LauncherRuntime::for_song(&song);
        // 事前確保は off-RT (live では publish 側 / export では walk の頭)。
        let mut out = Vec::with_capacity(4096);
        let mut active = NoteLedger::default();
        let renderer = AudioClipRenderer::empty();
        let mut accum: Vec<crate::audio_clip_renderer::TapeCursor> = Vec::with_capacity(8);
        let mut engines = Vec::new();
        let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut l = vec![0.0f32; 512];
        let mut r = vec![0.0f32; 512];
        let mut render_seq = 0u64;
        let name = format!("daw01-rt-launcher-{}", std::process::id());
        // ランチャー行は project ごとの伸びる telemetry 面に書く (`docs/plan_unbounded_tracks.md` §3)。
        let rows = u32::try_from(crate::launcher::row_capacity(&song).0).expect("rows");
        let telemetry = common::audio_bridge::TelemetryPlane::create(
            &name,
            common::audio_bridge::plane_id(std::process::id(), 1),
            common::audio_bridge::PlaneCapacity { launcher_rows: rows, ..Default::default() },
        )
        .expect("plane");
        let telemetry = &telemetry;

        // 索引は live では song と同じ便で届く (off-RT で作る)。
        let index = common::song_index::SongIndex::build(&song);
        // 再生中の分割 (r.md #132) を検査に入れるための「note を割った」曲。セルの id は同じなので走行状態は
        // `song` のまま、MIDI の源だけを途中で差し替える (台帳の突き合わせで前半の片を止め、後ろの片を追う)。
        let mut split_song = song.clone();
        for content in split_song.clip_contents.values_mut() {
            if let ClipContent::Midi(m) = content {
                m.split_notes(|n| vec![n.start_beat + n.duration_beats * 0.5], 0.0);
            }
        }
        let split_index = common::song_index::SongIndex::build(&split_song);
        // 1 buffer 目は行の生成 (`Vec::push`) を含むので検査の外で回す。
        rt.update(&song, &index, BufferSpan::new(0.0, 120.0, 48_000, 512), LaunchQuantize::Off, true);

        let mut block = crate::launcher::LauncherBlock::with_capacity(rows as usize, rows as usize);

        // 以降が定常。セル発火 / シーン発火 / フォローアクションの遷移 /
        // ループ端を何度も跨ぐ描画を、まとめて 1 つの検査に入れる。
        assert_no_alloc::assert_no_alloc(|| {
            let mut beat = 0.0_f64;
            for i in 0..400usize {
                let _queued = match i {
                    8 => rt.push_request(LaunchRequest::Cell {
                        key: RowKey::track(1),
                        clip_id: 10,
                        press: common::protocol::CellPress::Fire,
                        immediate: false,
                    }),
                    24 => rt.push_request(LaunchRequest::Scene { scene_id: 2, pressed: true, immediate: false }),
                    64 => rt.push_request(LaunchRequest::StopAll { immediate: false }),
                    96 => rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false }),
                    200 => {
                        rt.on_transport_jump(-8.0);
                        true
                    }
                    _ => true,
                };
                if i == 200 {
                    beat -= 8.0;
                }
                let span = BufferSpan::new(beat, 120.0, 48_000, 512);
                rt.update(&song, &index, span, LaunchQuantize::Off, true);
                rt.snapshot_shown(&mut block);
                block.publish(telemetry, span.start_beat);
                let src = rt.rows().track_row(0);
                out.clear();
                // r.md #130: 移調を途中で何度も変えて、鳴っている note の鳴らし直しも検査に入れる。
                let transpose = if (i / 16) % 2 == 0 { 0 } else { 3 };
                let (midi_song, midi_index) = if (i / 24) % 2 == 0 { (&song, &index) } else { (&split_song, &split_index) };
                collect_row_midi(
                    Some(midi_song), midi_index, 0, src, 48_000, beat, 120.0, 512, transpose, None, &mut out, &mut active,
                );
                render_row_audio(
                    &renderer,
                    0,
                    src,
                    &mut l,
                    &mut r,
                    beat,
                    120.0,
                    48_000,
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
                beat += 512.0 * 120.0 / (60.0 * 48_000.0);
            }
            // 検査の中で本当に走ったことを確かめる (何も鳴っていないと
            // `for_each_segment` が即 return して素通りする)。
            assert!(!active.is_empty() || !out.is_empty());
        });
        let _: &RowSourceTable = rt.rows();
    }
}
