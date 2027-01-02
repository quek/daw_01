//! Walks the song's clips/notes and emits MIDI transitions for the next
//! audio buffer. Owned by daw_audio; called from each track's worker
//! before handing events off to the plugin host.
//!
//! Migrated from `daw_plugin_host` as part of A2 (audio-engine refactor).

use common::model::{Clip, FULL_NOTE_PROBABILITY, Note, Song, at_or_after};
use common::process_data::MAX_EVENTS;
use common::song_index::{RangeIndex, SongIndex};

use crate::note_ledger::{NoteLedger, SoundingNote};
use crate::pitch_map::PitchMap;

/// note-on / note-off。 `note_id` は **発音台帳 ([`NoteLedger`]) が note-on ごとに振った
/// voice id** で、off は on と同じ id を運ぶ (CLAP / VST3 は id で voice を探す)。 既定値は
/// `common::plugin_metadata::sing_note_id(clip.id, note.id)` (daw_gui の VOICEVOX メタデータの
/// 鍵と同じ値、r.md #75) で、同時に鳴っている音と重なるときだけ台帳が別の id を振る
/// (r.md #132、`note_ledger` の module doc)。 talk の読み上げトリガは台帳を通らず
/// `talk_event_id` を運ぶ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoteTransition {
    On { note_id: u32, key: u8, velocity: f64 },
    Off { note_id: u32, key: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimedNoteEvent {
    pub time: u32,
    pub event: NoteTransition,
}

/// Per-track state owned exclusively by the audio worker that processes
/// the track. Survives across buffers so notes don't get cut on Stop /
/// loop-wrap.
#[derive(Default)]
pub struct PerTrackState {
    /// **発音台帳** ([`NoteLedger`]): この track で鳴っている note の voice id / 送った鍵盤 / 住所。
    /// Stop / loop wrap / seek の一括消音と、通常の Off / 鳴らし直し / 鳴るべきでなくなった発音の
    /// 停止が引く。**voice id を持ち回るのが要点** — CLAP / VST3 のプラグインは
    /// note-off をノート id で voice に当てる (`-1` だけが「未指定」) ので、 `0` や別 id の
    /// Off は無視されて鳴りっぱなしになる (Surge XT で停止しても止まらなかった)。
    pub active_notes: NoteLedger,
    /// NoteOffs `(note_id, key)` that must fire at frame 0 of the *next* buffer (after
    /// Stop / clip-end) so notes don't hang.
    pub pending_offs: Vec<(u32, u8)>,
    /// r.md #117: この track の device chain 入力で最後に鳴ったノート (描き終えたブロックまで)。
    pub latest: LatestNote,
}

impl PerTrackState {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            active_notes: NoteLedger::default(),
            pending_offs: Vec::with_capacity(cap),
            latest: LatestNote::default(),
        }
    }
}

/// ブロックの頭の曲の位置と、frame の進み方。
#[derive(Debug, Clone, Copy)]
pub struct NoteClock {
    pub first_sample: u64,
    pub beat: f64,
    /// ここまでの折返しで戻った量。
    pub wrapped: common::mod_plane::Wrapped,
    pub bpm: f32,
    pub sample_rate: u32,
}

/// r.md #117: 最後に鳴ったノートの起点と、その note-off の秒。`Note` 起点のソースを **global** に落とすときに使う
/// (`mod_tick::TickInputs::latest_note`)。
#[derive(Debug, Clone, Copy, Default)]
pub struct LatestNote {
    /// 折返しで戻らない時刻 ([`common::mod_plane::Wrapped`])。
    pub anchor: Option<common::mod_graph::NoteAnchor>,
    /// `(note_id, key)` (note-off の対応付け。 同じ key の重なりでも別ノートの Off で release を書かない)。
    id: (u32, u8),
}

impl LatestNote {
    /// `clock` のブロックのイベント `ev` を受ける。
    pub fn hear(&mut self, ev: &TimedNoteEvent, clock: &NoteClock) {
        let (t, sr) = (f64::from(ev.time), f64::from(clock.sample_rate.max(1)));
        // 整数のまま足す (ブロックの切り方で丸めが変わらない)。
        let secs = (clock.first_sample as i64 + clock.wrapped.samples + i64::from(ev.time)) as f64 / sr;
        match ev.event {
            NoteTransition::On { note_id, key, .. } => {
                let beat = clock.beat + clock.wrapped.beats + t * (f64::from(clock.bpm) / (60.0 * sr));
                *self = Self {
                    anchor: Some(common::mod_graph::NoteAnchor { beat, secs, release_secs: None }),
                    id: (note_id, key),
                };
            }
            NoteTransition::Off { note_id, key } => {
                if (note_id, key) == self.id
                    && let Some(a) = self.anchor.as_mut()
                    && a.release_secs.is_none()
                {
                    a.release_secs = Some(secs);
                }
            }
        }
    }
}

/// 1 buffer (またはランチャー区間) の時間窓。 `collect_events_for_buffer` が note ごとの
/// 発音判定 ([`emit_note_events`]) に渡す。
#[derive(Clone, Copy)]
struct BufferWindow {
    /// 窓の先頭拍 (= 区間の実効拍)。
    playhead_beats: f64,
    samples_per_beat: f64,
    /// 窓の長さ (frame)。
    frames: u32,
    /// 窓の先頭 frame の buffer 内 offset (アレンジ行は 0、 ランチャー区間はその開始 frame)。
    time_offset: u32,
}

impl BufferWindow {
    /// 拍 `beat` の境界の、窓の先頭からの frame (`common::timing::boundary_frame`、負 = 窓より前)。
    fn offset(&self, beat: f64) -> f64 {
        common::timing::boundary_frame(beat - self.playhead_beats, self.samples_per_beat)
    }

    /// 境界がこの窓の frame に落ちるなら、その buffer 内 frame。窓への振り分けも frame で行う — 拍で振り分けて
    /// frame を別に丸めると、窓の端ちょうどの note が「この窓の範囲外の frame」や隣の窓と 1 sample ずれた位置に出る。
    fn frame_in(&self, beat: f64) -> Option<u32> {
        let f = self.offset(beat);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        (f >= 0.0 && f < f64::from(self.frames)).then(|| f as u32 + self.time_offset)
    }

    /// この窓で On / chase / Off / 読み上げを出しうる拍の範囲 (**広めに**取る。`None` = 解けないので全件を見る)。
    ///
    /// `offset(b) >= 0` は `b > playhead - 1 sample` を、`offset(b) < frames` は `b < playhead + frames sample` を含意する
    /// ([`common::timing::boundary_frame`] の吸着は 1e-6 sample)。拍の丸め誤差ぶん両端に 2 sample の余白を足す。
    fn beat_span(&self) -> Option<(f64, f64)> {
        let spb = self.samples_per_beat;
        if !(spb.is_finite() && spb > 0.0) {
            return None;
        }
        let margin = 2.0 / spb;
        Some((self.playhead_beats - margin, self.playhead_beats + f64::from(self.frames) / spb + margin))
    }
}

/// 1 窓で見る clip / note の候補の上限 (スタックに置く。超えたら全件を元の並びで見る)。
const MAX_WINDOW_CLIPS: usize = 64;
const MAX_WINDOW_NOTES: usize = 256;

/// `items` のうち拍の範囲 `window` に掛かりうるものを **元の並び順で** `f` に渡す。索引が無い / 別の
/// snapshot の索引 / 候補が `N` を超える / 範囲が解けないときは全件を渡す (呼び出し側の判定はどちらでも同じ)。
/// RT 安全: 候補はスタックの配列に置く。
fn for_each_in_window<T, const N: usize>(
    items: &[T],
    ranges: Option<&RangeIndex>,
    window: Option<(f64, f64)>,
    mut f: impl FnMut(usize, &T),
) {
    if let (Some(ranges), Some((lo, hi))) = (ranges.filter(|r| r.built_for(items.len())), window) {
        let mut candidates = [0u32; N];
        if let Some(n) = ranges.overlapping(lo, hi, &mut candidates) {
            candidates[..n].iter().filter_map(|&i| Some((i as usize, items.get(i as usize)?))).for_each(|(i, item)| f(i, item));
            return;
        }
    }
    items.iter().enumerate().for_each(|(i, item)| f(i, item));
}

/// 台帳の発音 `s` を `time` で止める Off。
fn off_event(time: u32, s: SoundingNote) -> TimedNoteEvent {
    TimedNoteEvent { time, event: NoteTransition::Off { note_id: s.voice_id, key: s.key } }
}

/// `note` を鍵盤 `key` で `time` に鳴らし、台帳へ積む。 RT-safe: `out` は `MAX_EVENTS`、台帳は確保済み容量で
/// クランプ。 On を出せないときは台帳にも積まない (= 後で flush しても残らない)。
fn push_on(out: &mut Vec<TimedNoteEvent>, ledger: &mut NoteLedger, clip: &Clip, note: &Note, key: u8, time: u32) {
    if out.len() >= MAX_EVENTS {
        return;
    }
    if let Some(note_id) = ledger.note_on(clip.id, note.id, key, time) {
        let velocity = f64::from(note.played_velocity()) / 127.0;
        out.push(TimedNoteEvent { time, event: NoteTransition::On { note_id, key, velocity } });
    }
}

/// r.md #163: `note` の **1 回の発音を始める** (On の窓 / chase)。 発音確率 `probability` をここで 1 回だけ振り、
/// 鳴らすなら [`push_on`]、鳴らさないなら台帳にこの回の休みを覚える (Off も出さない。`note_ledger` の module doc
/// 「発音確率」)。 鳴っている音を新しい鍵盤で鳴らし直すとき (同じ回の続き) は振らずに [`push_on`] を呼ぶ。
///
/// バス / 台帳に空きが無ければ **振らずに** 次の窓へ回す (次の窓の chase が 1 回だけ振る)。 振ってから On や休みを
/// 積めないと、次の窓で同じ回を振り直して実効の確率が変わる / 休んだ回が途中から鳴る。
fn start_pass(
    out: &mut Vec<TimedNoteEvent>,
    ledger: &mut NoteLedger,
    clip: &Clip,
    note: &Note,
    key: u8,
    time: u32,
    probability: u8,
) {
    if out.len() >= MAX_EVENTS || !ledger.can_start(probability) {
        return;
    }
    if ledger.roll(probability) {
        push_on(out, ledger, clip, note, key, time);
    } else {
        ledger.rest(clip.id, note.id);
    }
}

/// 1 つの note の On / chase / 鳴らし直し / Off をこの窓で emit する ([`collect_events_for_buffer`] の本体)。
/// `note` は呼び出し側で muted / 長さ 0 / clip 窓外を除外済み。`key` はこの窓で鳴るべき鍵盤
/// (移調込み、範囲外で鳴らさないなら `None`)。`(start, end)` は鳴る区間 (content-local 拍)。`probability` はこの note の発音確率 (%、確率の対象外の
/// トラックでは 100。r.md #163)。
///
/// 台帳 ([`NoteLedger`]) は note の住所 `(clip.id, note.id)` で引き、Off と鳴らし直しは **台帳の voice id と
/// 送った鍵盤**で出す。この窓でも鳴り続ける発音には印を付ける ([`NoteLedger::keep`]) — 印の無い発音は
/// 窓の終わりに止まる ([`collect_events_for_buffer`])。発音確率で休んでいる回も同じ印で続き、終端で黙って終わる。
#[allow(clippy::too_many_arguments)]
fn emit_note_events(
    win: BufferWindow,
    clip: &Clip,
    clip_end_beats: f64,
    note: &Note,
    (start, end): (f64, f64),
    key: Option<u8>,
    probability: u8,
    out: &mut Vec<TimedNoteEvent>,
    ledger: &mut NoteLedger,
) {
    // beat-domain で note の絶対 beat 位置を求める。 Off は clip 末端
    // で clamp (= 旧 sample-domain ロジックと同 idiom)。
    let on_abs_beat = clip.content_to_song_beat(start);
    let raw_off_abs_beat = clip.content_to_song_beat(end);
    let off_abs_beat = raw_off_abs_beat.min(clip_end_beats);
    let sounding = ledger.get(clip.id, note.id);

    if let Some(on_frame) = win.frame_in(on_abs_beat) {
        // この窓で発音が始まる。同じ note の古い発音 (再生中に後ろへ動かした等) が台帳に残っていれば、
        // 台帳の鍵盤で先に止める (同時刻は Off → On の順に並ぶ)。
        if let Some(old) = sounding {
            if out.len() >= MAX_EVENTS {
                ledger.keep(clip.id, note.id);
                return;
            }
            ledger.take(clip.id, note.id, on_frame);
            out.push(off_event(on_frame, old));
        }
        // r.md #163: 前の回の休みはこの回の頭で忘れ、この回の分を振り直す。
        ledger.end_rest(clip.id, note.id);
        if let Some(key) = key {
            start_pass(out, ledger, clip, note, key, on_frame, probability);
        }
    } else if win.offset(on_abs_beat) < 0.0 {
        // 残りが 1 sample 未満の note は追わない / 鳴らし直さない (鳴らしても 1 sample の断片)。残りが
        // 1 sample 以上なら Off は `boundary_frame` で frame 1 以降に落ちるので、同時刻の Off → On
        // (`collect_events_for_buffer` 末尾の sort 契約) で On が Off の後に残る stuck note にもならない。
        let remains = (off_abs_beat - win.playhead_beats) * win.samples_per_beat >= 1.0 - 1e-6;
        // 終わった回 (再生中に短くして終端が窓の先頭より前へ動いた等) の休みは延ばさない — 印を付けなければ
        // 窓の終わりの突き合わせが忘れる。
        let resting = sounding.is_none() && remains && ledger.is_resting(clip.id, note.id);
        match (sounding, key) {
            // 終わりかけ: この窓の Off (下、台帳の鍵盤) が止める。Off を取りこぼしていた発音は印が無いので
            // 窓の終わりの突き合わせが止める。
            (Some(_), _) if !remains => {}
            // 鳴っている鍵盤のまま続く (定常再生)。
            (Some(s), Some(k)) if s.key == k => ledger.keep(clip.id, note.id),
            // バスが満杯なら鳴らし直しは次の窓に回す (印を付けて止めさせない)。
            (Some(_), _) if out.len() + 2 > MAX_EVENTS => ledger.keep(clip.id, note.id),
            // r.md #130 (確定仕様 Q3): 鳴っている鍵盤と今鳴るべき鍵盤が違う (再生中に音程 / 移調 / 追従が
            // 変わった) → 台帳の鍵盤を窓の先頭で止め、新しい鍵盤で鳴らし直す (範囲外になったら止めるだけ)。
            (Some(s), next) => {
                ledger.take(clip.id, note.id, win.time_offset);
                out.push(off_event(win.time_offset, s));
                if let Some(k) = next {
                    push_on(out, ledger, clip, note, k, win.time_offset);
                }
            }
            // r.md #120 (note chase): 窓の先頭を **跨いで鳴っているはずなのに台帳に無い** note は、その場で
            // On を出す。「台帳に無い」は Play の起点 / seek / アレンジの行の loop wrap / ランチャー区間の切れ目 (どれも台帳を
            // 空にする) と、範囲書き出しの走査開始と、再生中の分割で生まれた後ろの片を全部同じ条件で拾う
            // (= 経路ごとの「chase して」 flag を配らない)。定常再生中は On を出した時点で台帳に入るので
            // 二度は鳴らない。
            // r.md #163: 発音確率で休んでいる回は終端 (下) まで休んだまま続く — chase で振り直して途中から
            // 鳴らさない。chase で始める回 (Play の起点 / ループの巻き戻し等) は、その回の分をここで振る。
            (None, _) if resting => ledger.keep(clip.id, note.id),
            (None, Some(k)) if remains => start_pass(out, ledger, clip, note, k, win.time_offset, probability),
            (None, _) => {}
        }
    }
    if off_abs_beat > on_abs_beat
        && let Some(off_frame) = win.frame_in(off_abs_beat)
    {
        // r.md #163: 休んだ回は Off を出さずに終える (鳴らしていない音を止めにいかない)。
        ledger.end_rest(clip.id, note.id);
        // RT-safe: `out` 容量超過時は Off を emit せず、台帳からも外さない (= 次の窓の突き合わせ / Stop /
        // loop-wrap flush で NoteOff が送られ note が残らない)。push できない Off を握りつぶして追跡解除すると
        // stuck note になる。鳴らしていない note (On を出せなかった / 追わなかった) には出さない。
        if out.len() < MAX_EVENTS
            && let Some(s) = ledger.take(clip.id, note.id, off_frame)
        {
            out.push(off_event(off_frame, s));
        }
    }
}

/// Walk every clip on `track_idx` and emit `On` / `Off` events whose frame (`common::timing::boundary_frame`)
/// falls inside the buffer `[0, frames)`.
///
/// Phase 5 follow-up (MIDI tempo follow): beat-domain comparison。 caller の
/// engine が SongTempo lane を評価した `current_bpm` と、 累積 `playhead_beats`
/// を渡す。 sample-domain の `playhead: u64` は使わず (= 変動 tempo で sample
/// ↔ beat の線形変換が破綻するため)、 buffer 内の time offset (= note の sample
/// 位置) は `current_bpm` で beat → sample 換算する。 sub-buffer の tempo
/// 変化は scope 外 (= 1 buffer 内 constant tempo、 ~5..20ms なので user 体感 OK)。
///
/// `ledger` is the audio worker's running set of notes currently
/// sounding for this track (発音台帳) — the caller maintains it across buffers so it
/// can flush stuck notes on Stop / loop wrap.
///
/// RT-safe: pushes into the caller-provided `out` (pre-allocated capacity)
/// and uses `sort_unstable_by_key` (in-place pdqsort).
/// r.md #87 (クリップランチャー): `clips` が **イベント源**、`time_offset` が
/// **buffer 内の書き出し位置**。アレンジ行は `&track.clips` と `0` を渡す
/// (従来と完全に同じ挙動)。ランチャー行は「セル 1 つのスライス」と、
/// ループ端で割った区間の開始 frame を渡す。`playhead_beats` はその区間の実効拍。
/// 割り方は `crate::launcher::render` が唯一の口 (ここには分岐を持ち込まない)。
///
/// r.md #130 / #157: 鍵盤は `pitch` の写像 (コードトラックへの追従 → 曲の移調、[`PitchMap::note_key`]、範囲外は
/// 鳴らさない)。コードはノートの開始位置で決まる。移調量は呼び出し側が buffer 頭で解いた値。値が変わった窓では、
/// 鳴っている note を台帳の鍵盤で止めて新しい鍵盤で鳴らし直す ([`emit_note_events`])。窓の終わりに、鳴らすべき
/// note が見つからなかった台帳の発音を窓の先頭で止める ([`NoteLedger::release_unseen`])。
#[allow(clippy::too_many_arguments)]
pub fn collect_events_for_buffer<'p>(
    song: Option<&Song>,
    // `song` と同じ snapshot の索引 (窓に掛かる clip / note / event だけを見るため)。
    index: &SongIndex,
    track_idx: u32,
    clips: &[Clip],
    // `clips` の区間索引 (アレンジ行は `SongIndex::track_clips`、ランチャーのセル 1 つは `None`)。
    clip_ranges: Option<&RangeIndex>,
    sample_rate: u32,
    playhead_beats: f64,
    current_bpm: f32,
    frames: u32,
    time_offset: u32,
    // r.md #130 / #157: 書いた音 → 鳴らす鍵盤 (追従 → 移調、`crate::pitch_map`)。`i32` は移調だけ。
    pitch: impl Into<PitchMap<'p>>,
    // 曲の続きを描かない拍 ([`crate::graph::step::BlockEvents::ends_at`])。
    ends_at: Option<f64>,
    out: &mut Vec<TimedNoteEvent>,
    ledger: &mut NoteLedger,
) {
    let already = out.len();
    let pitch: PitchMap<'p> = pitch.into();
    let Some(song) = song else { return };
    if song.tracks.get(track_idx as usize).is_none() || current_bpm <= 0.0 {
        return;
    }

    let samples_per_beat = f64::from(sample_rate) * 60.0 / f64::from(current_bpm);
    let win = BufferWindow { playhead_beats, samples_per_beat, frames, time_offset };
    let window = win.beat_span();
    // 台帳の突き合わせ (`note_ledger` の module doc): 窓に掛かる note を見るたびに印を付け、印の無い発音を
    // 窓の終わりに止める。
    ledger.begin_window();
    // r.md #163: VOICEVOX の歌唱ノートは事前合成なので発音確率の対象外 (必ず鳴らす)。
    let probability_applies = !index.is_voicevox_vocal(track_idx as usize);

    // note の住所は `(clip.id, note.id)` (安定 id、アーキ不変条件 1)。 プラグインへ渡す note_id は
    // 台帳が note-on ごとに振る (`note_ledger`)。 通し番号の bookkeeping は要らない
    // (どの clip を skip しても影響しない)。
    for_each_in_window::<_, MAX_WINDOW_CLIPS>(clips, clip_ranges, window, |_, clip| {
        if clip.length_beats <= 0.0 {
            return;
        }
        let clip_end_beats = clip.start_beat + clip.length_beats;
        // clip が窓の外なら skip。note の On / Off と **同じ frame の規則** で判定する — 拍で判定すると、窓の端
        // ちょうどで終わる clip は「この窓では Off の frame が窓の外、次の窓では拍が clip の外」になり、Off が一度も
        // 出ない (stuck note)。終端が窓の frame 0 に落ちる clip は通す (その Off はこの窓で出る)。
        if win.offset(clip_end_beats) < 0.0 || win.offset(clip.start_beat) >= f64::from(frames) {
            return;
        }
        // v6 linked clip: notes は Song.clip_contents から取り出す。
        // 共有 clip 群は同じ content から同じ notes を見るので、 別々の
        // 配置位置 (clip.start_beat) で同じ内容が再生される。
        let notes: &[Note] = song.clip_contents.get(&clip.content_id).and_then(|c| c.notes()).unwrap_or(&[]);
        // r.md #44: clip は content への窓。 鳴らす note は content-local 拍で
        // `[content_offset_beats, +length_beats)` に **発音開始が入る** ものだけ
        // (= 左端 trim で隠れた note は鳴らない、門は `Clip::sounding_note_len`)。 linked clip は
        // content を共有するが窓は clip ごとに独立する。

        // 台帳は note の住所 `(clip.id, note.id)` で引くので、linked clip が同じ content を
        // 別の窓で鳴らしても off が取り違わない。
        let local = window.map(|(lo, hi)| (clip.song_to_content_beat(lo), clip.song_to_content_beat(hi)));
        let note_ranges = index.content_ranges(clip.content_id);
        let played = index.played_spans(clip.content_id);
        for_each_in_window::<_, MAX_WINDOW_NOTES>(notes, note_ranges, local, |i, note| {
            // 鳴らない note (ミュート / 窓の外 / 長さ 0) は On も Off も出さない (On だけ出すと stuck note になる)。
            if clip.sounding_note_len(note).is_none() {
                return;
            }
            let written = (note.start_beat, note.start_beat + note.duration_beats);
            let Some(mut span) = played.get(i).map_or(Some(written), |&p| clip.played_span(note, p)) else { return };
            if ends_at.is_some_and(|end| at_or_after(clip.content_to_song_beat(note.start_beat), end)) {
                span.0 = span.0.max(note.start_beat);
            }
            let key = pitch.note_key(clip, note, clip.content_to_song_beat(note.start_beat));
            let probability = if probability_applies { note.probability } else { FULL_NOTE_PROBABILITY };
            emit_note_events(win, clip, clip_end_beats, note, span, key, probability, out, ledger);
        });
    });
    // 窓に鳴らすべき note が見つからなかった発音 (再生中に分割で前半の片が短くなった / 短くした / 消した /
    // ミュートした / trim や移動で窓の外へ出た) は、その Off がもう来ないので窓の先頭で止める。バスが満杯なら
    // 残す (次の窓 / 停止の一括消音が拾う)。
    ledger.release_unseen(|s| {
        if out.len() >= MAX_EVENTS {
            return false;
        }
        out.push(off_event(time_offset, s));
        true
    });

    // (talk) 読み上げトリガ (`docs/plan_voicevox_talk.md` §3.4)。VOICEVOX デバイス付き
    // トラックの字幕クリップの頭で、合成 note_on を発火する。
    // note_id = `talk_event_id(clip.id)` (= builtin の note_offsets と対応する
    // high band id)。builtin は wav 終端で自動 drain するので note_off は不要 (= 台帳
    // にも積まない)。読み上げない字幕 (空テキスト / 分割の続きの片 / ミュート) は flush 側
    // (sync_vocal_metadata) と同条件 (`Clip::reading`) で skip する。歌唱 MIDI clip と
    // talk Text clip が混在しても、
    // note_id (= `sing_note_id`、`[0, TALK_EVENT_ID_BASE)`) と event_id (= high band) は
    // 衝突しない。
    if index.is_voicevox_vocal(track_idx as usize) {
        // 発火するのは clip の頭なので、窓に掛からない clip は何も出さない。
        for_each_in_window::<_, MAX_WINDOW_CLIPS>(clips, clip_ranges, window, |_, clip| {
            if clip.length_beats > 0.0
                && let Some(time) = win.frame_in(clip.start_beat)
                && song.clip_contents.get(&clip.content_id).and_then(|c| clip.reading(c)).is_some()
                && out.len() < MAX_EVENTS
            {
                out.push(TimedNoteEvent {
                    time,
                    event: NoteTransition::On {
                        note_id: common::plugin_metadata::talk_event_id(clip.id),
                        key: 0,
                        velocity: 1.0,
                    },
                });
            }
        });
    }

    // CLAP requires in-events sorted by time. At equal times, Off must come
    // before On so a re-attack at the same frame doesn't drop because the
    // synth saw On→Off in the same buffer.
    // 先に積んであった分 (弾いたノートなど) の順は変えない。
    crate::chord_audition::sort_bus(&mut out[already..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::{ClipContent, ClipKey, MidiContent, Track};

    /// ラベル付きの「Song を変える編集」(テーブル駆動のテスト用)。
    type LabeledEdit = (&'static str, fn(&mut Song));
    /// ラベル付きの「Song を拍の位置で変える編集」(分割のテスト用)。
    type LabeledEditAt = (&'static str, fn(&mut Song, f64));

    /// テスト用の薄いラッパ: アレンジ行 (= その track の `clips` 全部) を
    /// buffer 先頭から集める (`clips` = 源、`time_offset` = 0)。
    /// ランチャー行の分割は `crate::launcher::render` 側でテストする。
    #[allow(clippy::too_many_arguments)]
    fn collect(
        song: Option<&Song>,
        track_idx: u32,
        sample_rate: u32,
        playhead_beats: f64,
        current_bpm: f32,
        frames: u32,
        out: &mut Vec<TimedNoteEvent>,
        active_notes: &mut NoteLedger,
    ) {
        collect_transposed(song, track_idx, sample_rate, playhead_beats, current_bpm, frames, 0, out, active_notes);
    }

    /// [`collect`] の移調つき版。
    #[allow(clippy::too_many_arguments)]
    fn collect_transposed(
        song: Option<&Song>,
        track_idx: u32,
        sample_rate: u32,
        playhead_beats: f64,
        current_bpm: f32,
        frames: u32,
        transpose: i32,
        out: &mut Vec<TimedNoteEvent>,
        active_notes: &mut NoteLedger,
    ) {
        let empty: &[Clip] = &[];
        let clips = song
            .and_then(|s| s.tracks.get(track_idx as usize))
            .map_or(empty, |t| t.clips.as_slice());
        let index = song.map_or_else(SongIndex::default, SongIndex::build);
        collect_events_for_buffer(
            song,
            &index,
            track_idx,
            clips,
            index.track_clips(track_idx as usize),
            sample_rate,
            playhead_beats,
            current_bpm,
            frames,
            0,
            transpose,
            None,
            out,
            active_notes,
        );
    }

    /// 台帳に鳴っている note の `(voice id, 鍵盤)`。
    fn sounding(ledger: &NoteLedger) -> Vec<(u32, u8)> {
        ledger.iter().map(|s| (s.voice_id, s.key)).collect()
    }

    /// `(clip_id, note_id)` の note が `key` で鳴っている台帳。
    fn sounding_note(clip_id: u32, note_id: u32, key: u8) -> NoteLedger {
        let mut ledger = NoteLedger::default();
        ledger.note_on(clip_id, note_id, key, 0);
        ledger
    }

    /// v23 single-chain: `Track` の `legacy_*` migration fields は `common`
    /// に `pub(crate)` で閉じているので、 downstream の test では
    /// `Track { .., ..Track::default() }` が E0451。 `Track::default()` を
    /// mutator で埋める helper で回避する。
    fn track(f: impl FnOnce(&mut Track)) -> Track {
        let mut t = Track::default();
        f(&mut t);
        t
    }

    fn one_note_song(start_beat: f64, duration_beats: f64, pitch: u8) -> Song {
        // v6: notes は Song.clip_contents に置く。 inline の `notes:` は
        // legacy field (空) のままで、 ensure_clip_contents が migrate する
        // 想定だが、 ここでは直接 clip_contents を構築して migrate を挟まず
        // production と同形にする。
        let mut song = Song {
            bpm: 120.0,
            ..Song::default()
        };
        let content_id = song.alloc_content_id();
        song.clip_contents.insert(
            content_id,
            ClipContent::Midi(MidiContent {
                notes: vec![Note {
                    id: 1,
                    start_beat,
                    duration_beats,
                    pitch,
                    velocity: 100,
                    muted: false,
                    probability: 100, feel: Default::default(),
                }],
                next_note_id: 2,
                ..Default::default()
            }),
        );
        song.tracks.push(track(|t| {
            t.id = 1;
            t.name = "T".into();
            t.clips = vec![Clip {
                id: 1,
                start_beat: 0.0,
                length_beats: 8.0,
                content_id,
                color: None,
                auto_lipsync: false,
                ..Default::default()
            }];
        }));
        song
    }

    /// 120 BPM, 48 kHz: samples_per_beat = 24000.
    const SR: u32 = 48000;
    const SPB: u64 = 24_000;

    /// engine と同じく buffer ごとに拍を足して (`+=`、浮動小数の誤差が溜まる) 進めても、clip 末端で切れる note の
    /// Off は必ず 1 回だけ出る。clip の範囲外判定だけ拍のままだと、末端が buffer の境界ちょうどに乗ったとき
    /// 「前の buffer では Off の frame が窓の外、次の buffer では拍が clip の外」になって Off が出ず、鳴りっぱなしになった。
    #[test]
    fn clip_末端で切れる_note_の_off_は_buffer_の切り方に依らず出る() {
        let song = one_note_song(7.0, 5.0, 60); // clip は 0..8 拍、note の Off は clip 末端 (8 拍) で切れる
        for frames in [256u32, 441, 480, 512, 1024] {
            let mut active = NoteLedger::default();
            let (mut ons, mut offs) = (0, 0);
            let mut playhead = 0.0f64;
            while playhead < 9.0 {
                let mut out = Vec::new();
                collect(Some(&song), 0, SR, playhead, 120.0, frames, &mut out, &mut active);
                for e in &out {
                    assert!(e.time < frames, "frames {frames}: buffer の外の frame {e:?}");
                    match e.event {
                        NoteTransition::On { .. } => ons += 1,
                        NoteTransition::Off { .. } => offs += 1,
                    }
                }
                playhead += f64::from(frames) / SPB as f64;
            }
            assert_eq!((ons, offs), (1, 1), "frames {frames}: On / Off は 1 回ずつ");
            assert!(active.is_empty(), "frames {frames}: 鳴りっぱなしの note が残った");
        }
    }

    /// ずれ (ストラム / ヒューマナイズ) の付いた note は、ずれた frame で 1 回だけ鳴り、終わりは書いたまま。どこから再生しても
    /// 二重に鳴らず、鳴り残らない。
    #[test]
    fn ずれた_note_はずれた所で_1_回だけ鳴る() {
        use common::model::NoteFeel;
        // (ずれ, 鳴る拍)。書いた位置は 2..3 拍。
        for (strum, timing, at) in [(0.25, 0.0, 2.25), (0.0, -0.1, 1.9), (0.5, -0.1, 2.4)] {
            let mut song = one_note_song(2.0, 1.0, 60);
            let notes = song.clip_contents.values_mut().next().and_then(|c| c.notes_mut()).unwrap();
            notes[0].feel = NoteFeel { strum, timing, velocity: -20 };
            for frames in [480u32, 1024] {
                let mut active = NoteLedger::default();
                let (mut ons, mut offs) = (Vec::new(), Vec::new());
                for i in 0..(4 * SPB / u64::from(frames)) {
                    let (mut out, head) = (Vec::new(), i * u64::from(frames));
                    collect(Some(&song), 0, SR, head as f64 / SPB as f64, 120.0, frames, &mut out, &mut active);
                    for e in &out {
                        match e.event {
                            NoteTransition::On { velocity, .. } => ons.push((head + u64::from(e.time), (velocity * 127.0).round())),
                            NoteTransition::Off { .. } => offs.push(head + u64::from(e.time)),
                        }
                    }
                }
                assert_eq!(ons, [((at * SPB as f64).round() as u64, 80.0)], "{at} 拍、{frames} frames");
                assert_eq!(offs, [3 * SPB]);
                assert!(active.is_empty());
            }
        }
    }

    /// ループの端 (書き出す範囲の終わり) ちょうどに書いたノートは、早く鳴るずれがあっても端の手前に漏れない。
    #[test]
    fn 端に書いたノートは早まっても手前で鳴らない() {
        let mut song = one_note_song(2.0, 1.0, 60);
        song.clip_contents.values_mut().next().and_then(|c| c.notes_mut()).unwrap()[0].feel.timing = -0.1;
        let index = SongIndex::build(&song);
        for (ends_at, leaks) in [(None, 1), (Some(2.0), 0), (Some(3.0), 1)] {
            let (mut out, mut ledger) = (Vec::new(), NoteLedger::default());
            // 1.5 拍から 2 拍の端まで。
            collect_events_for_buffer(
                Some(&song), &index, 0, &song.tracks[0].clips, None, SR, 1.5, 120.0, 12_000, 0, 0, ends_at, &mut out, &mut ledger,
            );
            assert_eq!(out.len(), leaks, "{ends_at:?}");
        }
    }

    #[test]
    fn note_starting_at_buffer_zero_emits_on_at_time_zero() {
        let song = one_note_song(0.0, 1.0, 60);
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            Some(&song),
            0,
            SR,
            0.0,
            120.0,
            1024,
            &mut out,
            &mut active,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].time, 0);
        assert!(matches!(out[0].event, NoteTransition::On { key: 60, .. }));
        assert_eq!(sounding(&active), vec![(common::plugin_metadata::sing_note_id(1, 1), 60)]);
    }

    /// muted clip は note イベントを 1 つも emit しない。
    #[test]
    fn muted_clip_emits_no_note_events() {
        let mut song = one_note_song(0.0, 1.0, 60);
        song.tracks[0].clips[0].muted = true;
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            Some(&song),
            0,
            SR,
            0.0,
            120.0,
            1024,
            &mut out,
            &mut active,
        );
        assert!(out.is_empty(), "muted clip must emit no events");
        assert!(active.is_empty());
    }

    /// muted note を skip しても、 同 clip 内の sibling note の `note_id`
    /// (= `sing_note_id(clip.id, note.id)`) はずれない (builtin VOICEVOX の
    /// note_id ↔ 合成 wav frame offset 対応を壊さないための不変条件)。
    #[test]
    fn muted_note_skipped_but_sibling_keeps_stable_note_id() {
        let mut song = one_note_song(0.0, 1.0, 60);
        let cid = song.tracks[0].clips[0].content_id;
        if let Some(ClipContent::Midi(m)) = song.clip_contents.get_mut(&cid) {
            // idx 0 = mute、 idx 1 = 鳴る (pitch 64)。
            m.notes[0].muted = true;
            m.notes.push(Note {
                id: 2,
                start_beat: 0.0,
                duration_beats: 1.0,
                pitch: 64,
                velocity: 100,
                muted: false,
                probability: 100, feel: Default::default(),
            });
        }
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            Some(&song),
            0,
            SR,
            0.0,
            120.0,
            1024,
            &mut out,
            &mut active,
        );
        let ons: Vec<_> = out
            .iter()
            .filter(|e| matches!(e.event, NoteTransition::On { .. }))
            .collect();
        assert_eq!(ons.len(), 1, "only the unmuted sibling emits On");
        let clip_id = song.tracks[0].clips[0].id;
        match ons[0].event {
            NoteTransition::On { note_id, key, .. } => {
                assert_eq!(key, 64);
                assert_eq!(
                    note_id,
                    common::plugin_metadata::sing_note_id(clip_id, 2),
                    "unmuted sibling keeps its stable note_id (clip.id, note.id)"
                );
            }
            NoteTransition::Off { .. } => unreachable!(),
        }
        assert_eq!(sounding(&active), vec![(common::plugin_metadata::sing_note_id(clip_id, 2), 64)]);
    }

    /// r.md #75 が直した欠陥の直接の回帰テスト: clip の**先頭に 1 音足しても**、
    /// 既存 note の `note_id` は変わらない (旧「通し index」では以降が全部ずれ、
    /// builtin VOICEVOX のフレーズキャッシュも停止中プレビューも壊れていた)。
    #[test]
    fn note_id_is_unaffected_by_inserting_a_note_before_it() {
        let collect_id_for_pitch = |song: &Song, pitch: u8| -> u32 {
            let mut out = Vec::new();
            let mut active = NoteLedger::default();
            collect(Some(song), 0, SR, 0.0, 120.0, 4096, &mut out, &mut active);
            out.iter()
                .find_map(|e| match e.event {
                    NoteTransition::On { note_id, key, .. } if key == pitch => Some(note_id),
                    _ => None,
                })
                .expect("note on for pitch")
        };

        let mut song = one_note_song(0.0, 1.0, 60);
        let before = collect_id_for_pitch(&song, 60);

        // 先頭 (時間的にも Vec 上も前) に別の note を足す。
        let cid = song.tracks[0].clips[0].content_id;
        if let Some(ClipContent::Midi(m)) = song.clip_contents.get_mut(&cid) {
            m.notes.insert(
                0,
                Note {
                    id: 7,
                    start_beat: 0.0,
                    duration_beats: 0.25,
                    pitch: 48,
                    velocity: 100,
                    muted: false,
                    probability: 100, feel: Default::default(),
                },
            );
            m.next_note_id = 8;
        }
        let after = collect_id_for_pitch(&song, 60);
        assert_eq!(before, after, "既存 note の note_id は前挿入で変わらない");
    }

    /// r.md #132: 1 content の累積採番が基数を超えて `sing_note_id` が畳み込みで同じになる和音
    /// でも、同時に鳴る 2 音には別々の `note_id` が振られ、off は on と同じ id / 鍵盤で出る
    /// (途中で note の音程が変わると r.md #130 の鳴らし直しになり、旧鍵盤は鳴らした id で止まり、
    /// 新しい鍵盤もまだ鳴っている片方と重ならない id で鳴る)。
    #[test]
    fn colliding_default_ids_in_a_chord_get_distinct_note_ids_and_matching_offs() {
        let mut song = one_note_song(0.0, 1.0, 60);
        let cid = song.tracks[0].clips[0].content_id;
        let far_id = 1 + common::plugin_metadata::MAX_NOTES_PER_CLIP;
        song.clip_contents.get_mut(&cid).unwrap().notes_mut().expect("Midi variant").push(Note {
            id: far_id,
            start_beat: 0.0,
            duration_beats: 1.0,
            pitch: 64,
            velocity: 100,
            muted: false,
            probability: 100, feel: Default::default(),
        });
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(Some(&song), 0, SR, 0.0, 120.0, 1024, &mut out, &mut active);
        let ons: Vec<(u32, u8)> = out
            .iter()
            .filter_map(|e| match e.event {
                NoteTransition::On { note_id, key, .. } => Some((note_id, key)),
                NoteTransition::Off { .. } => None,
            })
            .collect();
        assert_eq!(ons.len(), 2);
        assert_ne!(ons[0].0, ons[1].0, "同時に鳴る 2 音の note_id は重ならない: {ons:?}");

        let (low, high) = (ons[0].0, ons[1].0);

        // 終わる直前の窓で 64 の音程を 65 へ変える: 64 は鳴らした id で窓の先頭に止まり、65 が鳴り直し、
        // 窓の frame 100 で両方の Off が出る。 走査は 60 (content の先頭) が先で、その Off は frame 100 なのに
        // 台帳からは 65 の On (frame 0) より前に外れる — 60 の id を 65 に渡すと frame 0..100 の間 2 つの voice が
        // 同じ id になり、60 の Off が 65 も止める。
        song.clip_contents.get_mut(&cid).unwrap().notes_mut().expect("Midi variant")[1].pitch = 65;
        out.clear();
        let playhead_beats = (SPB - 100) as f64 / SPB as f64;
        collect(Some(&song), 0, SR, playhead_beats, 120.0, 200, &mut out, &mut active);
        let mut events: Vec<(u32, bool, u32, u8)> = out
            .iter()
            .map(|e| match e.event {
                NoteTransition::On { note_id, key, .. } => (e.time, true, note_id, key),
                NoteTransition::Off { note_id, key } => (e.time, false, note_id, key),
            })
            .collect();
        events.sort_unstable();
        let retrigger = events.iter().find(|e| e.1).map(|e| e.2).expect("65 の鳴らし直し");
        assert_ne!(retrigger, low, "frame 100 まで鳴る 60 の id を 65 に渡さない: {events:?}");
        assert_eq!(
            events,
            {
                let mut expected =
                    vec![(0, false, high, 64), (0, true, retrigger, 65), (100, false, low, 60), (100, false, retrigger, 65)];
                expected.sort_unstable();
                expected
            },
            "off は on と同じ (note_id, 鍵盤)"
        );
        assert!(active.is_empty());
    }

    /// 同じ窓で「frame 100 で終わる音」と「frame 50 で始まる、既定 id が同じ音」が並ぶと、走査は先に並ぶ前者を
    /// 台帳から外してから後者を鳴らす。後者に前者の id を振ると frame 50..100 の間 2 つの voice が同じ id になり、
    /// 前者の Off が後者を止める。後者は別の id で鳴り、それぞれの Off はそれぞれの id で出る。
    #[test]
    fn a_note_starting_before_another_notes_off_in_the_same_window_does_not_take_its_id() {
        let mut song = one_note_song(0.0, 1.0, 60);
        let cid = song.tracks[0].clips[0].content_id;
        let far_id = 1 + common::plugin_metadata::MAX_NOTES_PER_CLIP;
        song.clip_contents.get_mut(&cid).unwrap().notes_mut().expect("Midi variant").push(Note {
            id: far_id,
            start_beat: (SPB - 50) as f64 / SPB as f64,
            duration_beats: 0.5,
            pitch: 64,
            velocity: 100,
            muted: false,
            probability: 100, feel: Default::default(),
        });
        let mut active = NoteLedger::default();
        let mut out = Vec::new();
        collect(Some(&song), 0, SR, 0.0, 120.0, 1024, &mut out, &mut active);
        let first = sounding(&active);
        assert_eq!(first.len(), 1);

        out.clear();
        collect(Some(&song), 0, SR, (SPB - 100) as f64 / SPB as f64, 120.0, 200, &mut out, &mut active);
        let events: Vec<(u32, bool, u32, u8)> = out
            .iter()
            .map(|e| match e.event {
                NoteTransition::On { note_id, key, .. } => (e.time, true, note_id, key),
                NoteTransition::Off { note_id, key } => (e.time, false, note_id, key),
            })
            .collect();
        let [(50, true, second, 64), (100, false, off_id, 60)] = events[..] else {
            panic!("frame 50 に 64 の On、frame 100 に 60 の Off: {events:?}");
        };
        assert_eq!(off_id, first[0].0);
        assert_ne!(second, first[0].0, "frame 100 まで鳴る音の id を frame 50 の On に渡さない");
    }

    #[test]
    fn note_off_emitted_in_buffer_containing_end() {
        let song = one_note_song(0.0, 1.0, 60);
        let mut out = Vec::new();
        let mut active = sounding_note(1, 1, 60);
        // SPB-100 samples ≈ beat 0.9958 (= 1 beat 直前)、 buffer 200 frames で
        // beat 1.0 の note off を捕まえる。 sample→beat 換算は `samples / SPB`。
        let playhead_beats = (SPB - 100) as f64 / SPB as f64;
        collect(
            Some(&song),
            0,
            SR,
            playhead_beats,
            120.0,
            200,
            &mut out,
            &mut active,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0].event, NoteTransition::Off { key: 60, .. }));
        assert!(active.is_empty(), "active set must drop the off note");
    }

    #[test]
    fn note_entirely_inside_buffer_emits_on_then_off() {
        let song = one_note_song(0.0, 0.01, 60);
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            Some(&song),
            0,
            SR,
            0.0,
            120.0,
            1024,
            &mut out,
            &mut active,
        );
        assert_eq!(out.len(), 2);
        assert!(matches!(out[0].event, NoteTransition::On { key: 60, .. }));
        assert!(matches!(out[1].event, NoteTransition::Off { key: 60, .. }));
        assert!(out[0].time < out[1].time);
        assert!(active.is_empty());
    }

    #[test]
    fn chord_emits_two_ons_at_same_time() {
        let mut song = one_note_song(0.0, 1.0, 60);
        let cid = song.tracks[0].clips[0].content_id;
        song.clip_contents
            .get_mut(&cid)
            .unwrap()
            .notes_mut()
            .expect("Midi variant")
            .push(Note {
                id: 2,
                start_beat: 0.0,
                duration_beats: 1.0,
                pitch: 64,
                velocity: 100,
                muted: false,
                probability: 100, feel: Default::default(),
            });
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            Some(&song),
            0,
            SR,
            0.0,
            120.0,
            1024,
            &mut out,
            &mut active,
        );
        assert_eq!(out.len(), 2);
        for e in &out {
            assert_eq!(e.time, 0);
            assert!(matches!(e.event, NoteTransition::On { .. }));
        }
        let mut keys: Vec<u8> = active.iter().map(|s| s.key).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec![60, 64]);
    }

    #[test]
    fn no_song_returns_empty() {
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            None,
            0,
            SR,
            0.0,
            120.0,
            1024,
            &mut out,
            &mut active,
        );
        assert!(out.is_empty());
        assert!(active.is_empty());
    }

    /// r.md #120: note の途中から再生を始めても (= buffer 先頭が note を跨ぐ) その note は
    /// 鳴る。 On は区間先頭の frame に出て追跡集合へ入り、 次の buffer では二度と出ない。
    /// Off は本来の位置に出る。
    #[test]
    fn note_straddling_buffer_start_is_chased_once() {
        let song = one_note_song(1.0, 2.0, 60);
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        // 1.5 拍目 (= note の真ん中) から 1 buffer。
        collect(Some(&song), 0, SR, 1.5, 120.0, 1024, &mut out, &mut active);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].time, 0);
        assert!(matches!(out[0].event, NoteTransition::On { key: 60, .. }));
        assert_eq!(active.len(), 1);

        // 追跡集合に居る間は再度 chase しない。
        out.clear();
        collect(Some(&song), 0, SR, 1.5 + 1024.0 / SPB as f64, 120.0, 1024, &mut out, &mut active);
        assert!(out.is_empty(), "定常再生中に On を出し直さない: {out:?}");

        // Off は本来の位置 (3.0 拍) に出て追跡集合から外れる。
        out.clear();
        collect(Some(&song), 0, SR, 3.0 - 100.0 / SPB as f64, 120.0, 200, &mut out, &mut active);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].time, 100);
        assert!(matches!(out[0].event, NoteTransition::Off { key: 60, .. }));
        assert!(active.is_empty());

        // ランチャー区間 (`time_offset > 0`) では区間の開始 frame に出る。
        out.clear();
        let index = SongIndex::build(&song);
        collect_events_for_buffer(
            Some(&song), &index, 0, &song.tracks[0].clips, index.track_clips(0), SR, 1.5, 120.0, 512, 512, 0,
            None, &mut out, &mut active,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].time, 512);
    }

    /// r.md #120: 残りが 1 sample 未満の note は追わない (同 frame の Off → On で stuck になる)。
    #[test]
    fn note_ending_at_buffer_start_is_not_chased() {
        let song = one_note_song(1.0, 1.0, 60);
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(Some(&song), 0, SR, 2.0 - 0.5 / SPB as f64, 120.0, 1024, &mut out, &mut active);
        assert!(out.iter().all(|e| matches!(e.event, NoteTransition::Off { .. })), "{out:?}");
        assert!(active.is_empty());
    }

    /// `(time, On か, key)` の列。
    fn transitions(out: &[TimedNoteEvent]) -> Vec<(u32, bool, u8)> {
        out.iter()
            .map(|e| match e.event {
                NoteTransition::On { key, .. } => (e.time, true, key),
                NoteTransition::Off { key, .. } => (e.time, false, key),
            })
            .collect()
    }

    /// r.md #130 (確定仕様 Q3 / Q4): 再生中に移調が変わると、鳴っている note は **台帳の鍵盤で** 止まり新しい
    /// 鍵盤で鳴り直す。範囲外 (127 超) へ出たら止まるだけで、戻れば鳴り直す。最後の Off も台帳の鍵盤で出て、
    /// 台帳に何も残らない。
    #[test]
    fn 再生中に移調が変わると台帳の鍵盤で止めて新しい鍵盤で鳴らし直す() {
        let song = one_note_song(0.0, 4.0, 120);
        let id = common::plugin_metadata::sing_note_id(1, 1);
        let mut active = NoteLedger::default();
        let mut step = |beat: f64, frames: u32, transpose: i32| {
            let mut out = Vec::new();
            collect_transposed(Some(&song), 0, SR, beat, 120.0, frames, transpose, &mut out, &mut active);
            (transitions(&out), sounding(&active))
        };
        assert_eq!(step(0.0, 512, 0), (vec![(0, true, 120)], vec![(id, 120)]));
        assert_eq!(step(1.0, 512, 2), (vec![(0, false, 120), (0, true, 122)], vec![(id, 122)]), "鳴らし直し");
        assert_eq!(step(1.5, 512, 2), (vec![], vec![(id, 122)]), "同じ移調のままなら何も出さない");
        assert_eq!(step(2.0, 512, 12), (vec![(0, false, 122)], vec![]), "範囲外へ出たら止めるだけ");
        assert_eq!(step(2.5, 512, 12), (vec![], vec![]), "範囲外の間は鳴らさない");
        assert_eq!(step(3.0, 512, -1), (vec![(0, true, 119)], vec![(id, 119)]), "範囲に戻れば途中から鳴る");
        let end = 4.0 - 100.0 / SPB as f64;
        assert_eq!(step(end, 200, -1), (vec![(100, false, 119)], vec![]), "Off は台帳の鍵盤 (本来の位置)");
    }

    /// r.md #130 が一緒に直した既存の欠陥: 再生中にノートの音程を変えると (↑↓ / スケール補正)、旧鍵盤を止めて
    /// 新しい鍵盤で鳴らし直す。以前は Off を `note.pitch` から計算し直していたので、旧鍵盤が停止まで鳴り残った。
    #[test]
    fn 再生中にノートの音程を変えても旧鍵盤が残らない() {
        let mut song = one_note_song(0.0, 4.0, 60);
        let mut active = NoteLedger::default();
        let mut out = Vec::new();
        collect(Some(&song), 0, SR, 0.0, 120.0, 512, &mut out, &mut active);
        assert_eq!(transitions(&out), vec![(0, true, 60)]);

        let cid = song.tracks[0].clips[0].content_id;
        song.clip_contents.get_mut(&cid).unwrap().notes_mut().expect("Midi")[0].pitch = 64;
        out.clear();
        collect(Some(&song), 0, SR, 1.0, 120.0, 512, &mut out, &mut active);
        assert_eq!(transitions(&out), vec![(0, false, 60), (0, true, 64)]);

        out.clear();
        collect(Some(&song), 0, SR, 4.0 - 100.0 / SPB as f64, 120.0, 200, &mut out, &mut active);
        assert_eq!(transitions(&out), vec![(100, false, 64)]);
        assert!(active.is_empty(), "鳴り残りが無い: {active:?}");
    }

    /// 再生中に鳴っている note を、Off がもう来ない形にする編集 (ミュート / 削除 / 終端を再生位置より手前へ
    /// 短くする / clip の右端・左端を trim して窓の外へ出す / clip を後ろへ動かす / clip ごとミュート) の後は、
    /// 次の窓の先頭で台帳の voice id と鍵盤で止まる。止めないと、その note の Off は二度と来ず停止まで鳴り続ける。
    #[test]
    fn 再生中に鳴らなくなった_note_は次の窓の先頭で止まる() {
        fn notes(s: &mut Song) -> &mut Vec<Note> {
            let cid = s.tracks[0].clips[0].content_id;
            s.clip_contents.get_mut(&cid).unwrap().notes_mut().expect("Midi")
        }
        let edits: [LabeledEdit; 7] = [
            ("note をミュート", |s| notes(s)[0].muted = true),
            ("note を削除", |s| notes(s).clear()),
            ("note の終端を再生位置より手前へ短くする", |s| notes(s)[0].duration_beats = 0.5),
            ("clip の右端を再生位置より手前へ trim", |s| s.tracks[0].clips[0].length_beats = 0.5),
            ("clip の左端を trim して note の発音開始を窓の外へ", |s| {
                let clip = &mut s.tracks[0].clips[0];
                clip.start_beat = 0.5;
                clip.length_beats = 7.5;
                clip.content_offset_beats = 0.5;
            }),
            ("clip を後ろへ動かす", |s| s.tracks[0].clips[0].start_beat = 16.0),
            ("clip をミュート", |s| s.tracks[0].clips[0].muted = true),
        ];
        for (label, edit) in edits {
            let mut song = one_note_song(0.0, 4.0, 60);
            let mut active = NoteLedger::default();
            let mut out = Vec::new();
            collect(Some(&song), 0, SR, 0.0, 120.0, 512, &mut out, &mut active);
            let on = sounding(&active);
            edit(&mut song);
            out.clear();
            collect(Some(&song), 0, SR, 1.0, 120.0, 512, &mut out, &mut active);
            let offs: Vec<(u32, u32, u8)> = out
                .iter()
                .map(|e| match e.event {
                    NoteTransition::Off { note_id, key } => (e.time, note_id, key),
                    NoteTransition::On { .. } => panic!("{label}: On が出た {out:?}"),
                })
                .collect();
            assert_eq!(offs, vec![(0, on[0].0, on[0].1)], "{label}: 台帳の voice id / 鍵盤で窓の先頭に止まる");
            assert!(active.is_empty(), "{label}: {active:?}");
        }
    }

    /// `out` の `(On の数, Off の数)`。
    fn count_transitions(out: &[TimedNoteEvent]) -> (usize, usize) {
        out.iter().fold((0, 0), |(on, off), e| match e.event {
            NoteTransition::On { .. } => (on + 1, off),
            NoteTransition::Off { .. } => (on, off + 1),
        })
    }

    /// r.md #132 が引き継いだ欠陥: 再生中に鳴っている note を E / Shift+E で割ると、前半の片の Off の frame は
    /// もう窓を過ぎているので出ず、台帳に残って停止まで鳴り続け、後ろの片は chase で同じ鍵盤をもう一度 On して
    /// いた。今は割った次の窓で前半の片を止め、後ろの片を鳴らす (台帳は後ろの片 1 本だけ)。ノートの分割
    /// (ピアノロール) とクリップの分割 (content も切って窓を割る) の両方で、最後に Off が出て鳴り残りが無い。
    /// 切り口がまだ再生位置より先なら、割った瞬間には何も出さず本来の位置で Off → On する。
    #[test]
    fn 再生中に鳴っている_note_を分割しても鳴り残らず二重に鳴らない() {
        /// ピアノロールの E: note を content 拍 `at` で割る。
        fn split_note(song: &mut Song, at: f64) {
            let cid = song.tracks[0].clips[0].content_id;
            let m = match song.clip_contents.get_mut(&cid) {
                Some(ClipContent::Midi(m)) => m,
                _ => panic!("Midi"),
            };
            assert_eq!(m.split_notes(|_| vec![at], 0.0).len(), 1);
        }
        /// アレンジの E: clip を拍 `at` で割る。
        fn split_clip(song: &mut Song, at: f64) {
            let (track, clip) = (&song.tracks[0], &song.tracks[0].clips[0]);
            let key = common::model::ClipKey { track_id: track.id, clip_id: clip.id };
            assert_eq!(song.split_clip(key, &[at]).len(), 2);
        }
        let cases: [LabeledEditAt; 2] = [("note の分割", split_note), ("clip の分割", split_clip)];
        let buf = 512u32;
        let step = f64::from(buf) / SPB as f64;
        for (label, split) in cases {
            for cut in [1.0, 3.0] {
                let mut song = one_note_song(0.0, 4.0, 60);
                let mut active = NoteLedger::default();
                let (mut ons, mut offs) = (0, 0);
                let mut beat = 0.0f64;
                let mut split_done = false;
                while beat < 6.0 {
                    if !split_done && beat >= 2.0 {
                        split(&mut song, cut);
                        split_done = true;
                        let mut out = Vec::new();
                        collect(Some(&song), 0, SR, beat, 120.0, buf, &mut out, &mut active);
                        if cut < beat {
                            assert_eq!(
                                transitions(&out),
                                vec![(0, false, 60), (0, true, 60)],
                                "{label} @{cut}: 割った次の窓で前半の片を止めて後ろの片を鳴らす"
                            );
                        } else {
                            assert!(out.is_empty(), "{label} @{cut}: 切り口が先なら割った瞬間は何も出さない {out:?}");
                        }
                        assert_eq!(active.len(), 1, "{label} @{cut}: 台帳は 1 本 {active:?}");
                        let (on, off) = count_transitions(&out);
                        (ons, offs) = (ons + on, offs + off);
                        beat += step;
                        continue;
                    }
                    let mut out = Vec::new();
                    collect(Some(&song), 0, SR, beat, 120.0, buf, &mut out, &mut active);
                    assert!(active.len() <= 1, "{label} @{cut}: 同じ鍵盤が二重に鳴っている {active:?}");
                    let (on, off) = count_transitions(&out);
                    (ons, offs) = (ons + on, offs + off);
                    beat += step;
                }
                assert_eq!(ons, offs, "{label} @{cut}: On と Off の数が合わない");
                assert_eq!(ons, 2, "{label} @{cut}: 元の発音と後ろの片の 2 回だけ鳴る");
                assert!(active.is_empty(), "{label} @{cut}: 鳴り残り {active:?}");
            }
        }
    }

    #[test]
    fn note_outside_buffer_emits_nothing() {
        let song = one_note_song(2.0, 1.0, 60);
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            Some(&song),
            0,
            SR,
            0.0,
            120.0,
            1000,
            &mut out,
            &mut active,
        );
        assert!(out.is_empty());
        assert!(active.is_empty());
    }

    #[test]
    fn note_extending_past_clip_end_is_clamped() {
        let mut song = one_note_song(7.0, 4.0, 60);
        song.tracks[0].clips[0].length_beats = 8.0;
        let playhead = 8 * SPB - 100;
        let frames = 200u32;
        let mut out = Vec::new();
        let mut active = sounding_note(1, 1, 60);
        // playhead (samples) を beat に変換: samples / SPB。
        let playhead_beats = playhead as f64 / SPB as f64;
        collect(
            Some(&song),
            0,
            SR,
            playhead_beats,
            120.0,
            frames,
            &mut out,
            &mut active,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0].event, NoteTransition::Off { key: 60, .. }));
        assert!(active.is_empty());
    }

    /// r.md #44: clip は content への窓。左端を trim (= `content_offset_beats` を
    /// 進める) した clip は、窓より前の note を鳴らさず、窓内の note は
    /// **song 上の同じ位置** で鳴る (= content が動いていない証拠)。
    #[test]
    fn left_trimmed_clip_hides_notes_before_the_window_and_keeps_the_rest_in_place() {
        // content: note@0 (1 拍) と note@2 (1 拍)。clip は [0,4) を見せている。
        let mut song = one_note_song(0.0, 1.0, 60);
        let cid = song.tracks[0].clips[0].content_id;
        song.clip_contents
            .get_mut(&cid)
            .unwrap()
            .notes_mut()
            .expect("Midi variant")
            .push(Note {
                id: 2,
                start_beat: 2.0,
                duration_beats: 1.0,
                pitch: 64,
                velocity: 100,
                muted: false,
                probability: 100, feel: Default::default(),
            });
        // 左端を 2 拍 trim: start 0→2 / length 4→2 / 窓 offset 0→2。
        {
            let clip = &mut song.tracks[0].clips[0];
            clip.start_beat = 2.0;
            clip.length_beats = 2.0;
            clip.content_offset_beats = 2.0;
        }
        // 窓の前 (content 0 拍 = song 0 拍) は鳴らない。
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(Some(&song), 0, SR, 0.0, 120.0, 1024, &mut out, &mut active);
        assert!(out.is_empty(), "trim で隠した note は発音しない: {out:?}");
        // 窓内の note は song 2 拍のまま (= content が動いていない)。
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(Some(&song), 0, SR, 2.0, 120.0, 1024, &mut out, &mut active);
        assert!(
            matches!(out.first().map(|e| &e.event), Some(NoteTransition::On { key: 64, .. })),
            "窓内の note は song 上の元の位置で鳴る: {out:?}"
        );
        assert_eq!(out[0].time, 0, "playhead=2 拍ちょうどで発音");
    }

    /// linked clip (= 同 `content_id`) が別々の窓を持てること。同じ content から
    /// 片方は前半 note を、もう片方は後半 note を鳴らす。
    #[test]
    fn linked_clips_sound_their_own_windows_of_the_shared_content() {
        let mut song = one_note_song(0.0, 1.0, 60);
        let cid = song.tracks[0].clips[0].content_id;
        song.clip_contents
            .get_mut(&cid)
            .unwrap()
            .notes_mut()
            .expect("Midi variant")
            .push(Note {
                id: 2,
                start_beat: 2.0,
                duration_beats: 1.0,
                pitch: 64,
                velocity: 100,
                muted: false,
                probability: 100, feel: Default::default(),
            });
        {
            let clip = &mut song.tracks[0].clips[0];
            clip.start_beat = 0.0;
            clip.length_beats = 2.0;
            clip.content_offset_beats = 0.0;
        }
        // content を共有する 2 本目: 窓は [2,4) を song 8 拍に置く。
        let mut linked = song.tracks[0].clips[0].clone();
        linked.id = 2;
        linked.start_beat = 8.0;
        linked.length_beats = 2.0;
        linked.content_offset_beats = 2.0;
        song.tracks[0].clips.push(linked);

        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(Some(&song), 0, SR, 0.0, 120.0, 1024, &mut out, &mut active);
        assert!(
            matches!(out.first().map(|e| &e.event), Some(NoteTransition::On { key: 60, .. })),
            "clip 1 の窓は前半 note だけ: {out:?}"
        );

        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(Some(&song), 0, SR, 8.0, 120.0, 1024, &mut out, &mut active);
        assert!(
            matches!(out.first().map(|e| &e.event), Some(NoteTransition::On { key: 64, .. })),
            "clip 2 の窓は後半 note だけを 8 拍で鳴らす: {out:?}"
        );
    }

    #[test]
    fn note_past_clip_end_is_skipped_entirely() {
        let mut song = one_note_song(10.0, 1.0, 60);
        song.tracks[0].clips[0].length_beats = 4.0;
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        let playhead_beats = (10 * SPB - 100) as f64 / SPB as f64;
        collect(
            Some(&song),
            0,
            SR,
            playhead_beats,
            120.0,
            200,
            &mut out,
            &mut active,
        );
        assert!(out.is_empty());
        assert!(active.is_empty());
    }

    #[test]
    fn output_is_sorted_with_off_before_on_at_same_time() {
        let mut song = Song {
            bpm: 120.0,
            ..Song::default()
        };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![
                    Note {
                        id: 1,
                        start_beat: 0.0,
                        duration_beats: 1.0,
                        pitch: 60,
                        velocity: 100,
                        muted: false,
                        probability: 100, feel: Default::default(),
                    },
                    Note {
                        id: 2,
                        start_beat: 1.0,
                        duration_beats: 1.0,
                        pitch: 60,
                        velocity: 100,
                        muted: false,
                        probability: 100, feel: Default::default(),
                    },
                ],
                next_note_id: 3,
                ..Default::default()
            }),
        );
        song.tracks.push(track(|t| {
            t.id = 1;
            t.name = "T".into();
            t.clips = vec![Clip {
                id: 1,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cid,
                color: None,
                auto_lipsync: false,
                ..Default::default()
            }];
        }));
        let mut out = Vec::new();
        let mut active = NoteLedger::default();
        collect(
            Some(&song),
            0,
            SR,
            0.0,
            120.0,
            (2 * SPB) as u32,
            &mut out,
            &mut active,
        );
        assert_eq!(out.len(), 3);
        assert!(matches!(out[0].event, NoteTransition::On { .. }));
        assert_eq!(out[0].time, 0);
        assert!(matches!(out[1].event, NoteTransition::Off { .. }));
        assert!(matches!(out[2].event, NoteTransition::On { .. }));
        assert_eq!(out[1].time, out[2].time);
    }

    /// r.md #132 残件 (2026-09-15 ユーザー決定): 読み上げの字幕クリップを割っても、読み上げのトリガは
    /// **最初の片の 1 回だけ** (続きの片は字幕だけ)。曲を頭から鳴らして数える。
    #[test]
    fn 分割した読み上げのトリガは最初の片の_1_回だけ() {
        use common::model::{Device, PluginInstance, TextContent};
        let mut song = Song { bpm: 120.0, ..Song::default() };
        let content_id = song.alloc_content_id();
        song.clip_contents.insert(content_id, ClipContent::Text(TextContent { text: "こんにちは".into(), ..TextContent::default() }));
        song.tracks.push(track(|t| {
            t.id = 1;
            t.devices.push(Device::Plugin(PluginInstance::with_ports(
                common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
                common::plugin_format::PluginFormat::Builtin,
                common::port_config::PortConfig { has_note_input: true, has_audio_output: true, ..Default::default() },
            )));
            t.clips = vec![Clip { id: 1, start_beat: 0.0, length_beats: 8.0, content_id, ..Default::default() }];
            t.next_clip_id = 2;
        }));
        let talk_ons = |song: &Song| -> Vec<(u64, u32)> {
            let (mut ons, mut ledger) = (Vec::new(), NoteLedger::default());
            for buffer in 0..(8 * SPB / 512 + 1) {
                let mut out = Vec::new();
                let playhead = (buffer * 512) as f64 / SPB as f64;
                collect(Some(song), 0, SR, playhead, 120.0, 512, &mut out, &mut ledger);
                ons.extend(out.iter().filter_map(|e| match e.event {
                    NoteTransition::On { note_id, .. } if note_id >= common::plugin_metadata::TALK_EVENT_ID_BASE => {
                        Some((buffer * 512 + u64::from(e.time), note_id))
                    }
                    _ => None,
                }));
            }
            ons
        };
        assert_eq!(talk_ons(&song).len(), 1, "前提: 分割前は 1 回");
        let mut clips_split = song.clone();
        assert_eq!(clips_split.split_clip(ClipKey { track_id: 1, clip_id: 1 }, &[3.0, 5.5]).len(), 3);
        assert_eq!(talk_ons(&clips_split).iter().map(|&(at, _)| at).collect::<Vec<_>>(), vec![0]);
    }

    /// r.md #163: 拍 1..3 の note を `(pitch, 発音確率)` ごとに 1 本ずつ置いた曲 (clip は 0..8 拍)。
    fn probability_song(notes: &[(u8, u8)]) -> Song {
        let mut song = one_note_song(1.0, 2.0, notes[0].0);
        let cid = song.tracks[0].clips[0].content_id;
        let m = song.clip_contents.get_mut(&cid).and_then(|c| c.notes_mut()).expect("Midi");
        m[0].probability = notes[0].1;
        for (&(pitch, probability), id) in notes[1..].iter().zip(2u32..) {
            m.push(Note { id, start_beat: 1.0, duration_beats: 2.0, pitch, velocity: 100, probability, ..Note::default() });
        }
        song
    }

    /// r.md #163: 1 回の演奏 — Play の起点 `start` 拍から 4 拍まで、engine と同じく 512 frame ずつ進めて出た全イベント。
    fn play_pass(song: &Song, start: f64, ledger: &mut NoteLedger) -> Vec<TimedNoteEvent> {
        let mut all = Vec::new();
        let mut playhead = start;
        while playhead < 4.0 {
            let mut out = Vec::with_capacity(MAX_EVENTS);
            collect(Some(song), 0, SR, playhead, 120.0, 512, &mut out, ledger);
            all.extend(out);
            playhead += 512.0 / SPB as f64;
        }
        all
    }

    /// 鍵盤 `key` の On / Off の voice id。
    fn on_off_voices(events: &[TimedNoteEvent], key: u8) -> (Vec<u32>, Vec<u32>) {
        let ons = events
            .iter()
            .filter_map(|e| match e.event {
                NoteTransition::On { note_id, key: k, .. } if k == key => Some(note_id),
                _ => None,
            })
            .collect();
        let offs = events
            .iter()
            .filter_map(|e| match e.event {
                NoteTransition::Off { note_id, key: k } if k == key => Some(note_id),
                _ => None,
            })
            .collect();
        (ons, offs)
    }

    /// r.md #163: 発音確率 0% は何度演奏しても鳴らず (Off も出さない)、100% は毎回鳴って閉じる。 頭から鳴らす回
    /// (On の窓で振る) と note の途中から鳴らす回 (chase で振る) の両方。
    #[test]
    fn 発音確率_0_は決して鳴らず_100_は必ず鳴る() {
        let song = probability_song(&[(60, 0), (64, 100)]);
        for start in [0.0, 2.0] {
            for pass in 0..64 {
                let mut ledger = NoteLedger::default();
                let events = play_pass(&song, start, &mut ledger);
                assert_eq!(on_off_voices(&events, 60), (vec![], vec![]), "start {start} 回 {pass}: 0% が鳴った");
                let (ons, offs) = on_off_voices(&events, 64);
                assert_eq!((ons.len(), &offs), (1, &ons), "start {start} 回 {pass}: 100% は 1 回鳴って同じ voice で閉じる");
                assert!(ledger.is_empty() && !ledger.is_resting(1, 1), "start {start} 回 {pass}: 台帳に残った");
            }
        }
    }

    /// r.md #163: 発音確率は **演奏の回ごとに** 振り直す (ループの巻き戻しで台帳を空にするたび)。 鳴らした回は必ず
    /// 同じ voice で 1 回だけ閉じ、休んだ回は Off も、note の途中からの On (chase の振り直し) も出さない。
    #[test]
    fn 発音確率は回ごとに振り直し_鳴らした回は必ず閉じ_休んだ回は何も出さない() {
        let song = probability_song(&[(60, 50)]);
        let mut ledger = NoteLedger::default();
        let (mut sounded, mut rested) = (0, 0);
        for pass in 0..200 {
            let start = if pass % 2 == 0 { 0.0 } else { 2.0 };
            let events = play_pass(&song, start, &mut ledger);
            let (ons, offs) = on_off_voices(&events, 60);
            match ons.len() {
                0 => {
                    assert!(offs.is_empty(), "回 {pass}: 休んだ回に Off が出た {events:?}");
                    rested += 1;
                }
                1 => {
                    assert_eq!(offs, ons, "回 {pass}: 鳴らした回は同じ voice で 1 回だけ閉じる");
                    sounded += 1;
                }
                n => panic!("回 {pass}: 1 回の演奏で {n} 回鳴った (休んだ回を振り直した) {events:?}"),
            }
            assert!(ledger.is_empty() && !ledger.is_resting(1, 1), "回 {pass}: 台帳に残った");
            // ループの巻き戻し (engine は鳴っている音を一括消音して台帳を空にする)。
            ledger.clear();
        }
        assert!(sounded > 20 && rested > 20, "回ごとに振り直していない: 鳴った {sounded} / 休んだ {rested}");
    }

    /// 再生中に曲が差し替わった (下段レーンを引いている) ら、まだ始まっていない発音には新しい確率とベロシティが効く。
    #[test]
    fn 再生中に変えた確率とベロシティは次の発音から効く() {
        let old = probability_song(&[(60, 100), (64, 0)]);
        let mut new = probability_song(&[(60, 0), (64, 100)]);
        let cid = new.tracks[0].clips[0].content_id;
        new.clip_contents.get_mut(&cid).and_then(|c| c.notes_mut()).expect("Midi")[1].velocity = 1;
        let mut ledger = NoteLedger::default();
        let mut out = Vec::with_capacity(MAX_EVENTS);
        collect(Some(&old), 0, SR, 0.0, 120.0, 512, &mut out, &mut ledger);
        assert!(out.is_empty(), "前提: ノートはまだ始まっていない");
        let events = play_pass(&new, 512.0 / SPB as f64, &mut ledger);
        assert_eq!(on_off_voices(&events, 60).0, [0u32; 0]);
        let ons: Vec<f64> = events
            .iter()
            .filter_map(|e| if let NoteTransition::On { key: 64, velocity, .. } = e.event { Some(velocity) } else { None })
            .collect();
        assert!(ons.len() == 1 && ons[0] < 0.02, "{ons:?}");
    }

    /// r.md #163: VOICEVOX の歌唱トラックは事前合成なので、発音確率を振らずに必ず鳴らす。
    #[test]
    fn 歌唱トラックでは発音確率を振らない() {
        use common::model::{Device, PluginInstance};
        let mut song = probability_song(&[(60, 0)]);
        song.tracks[0].devices.push(Device::Plugin(PluginInstance::with_ports(
            common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
            common::plugin_format::PluginFormat::Builtin,
            common::port_config::PortConfig { has_note_input: true, has_audio_output: true, ..Default::default() },
        )));
        let mut ledger = NoteLedger::default();
        let (ons, offs) = on_off_voices(&play_pass(&song, 0.0, &mut ledger), 60);
        assert_eq!((ons.len(), &offs), (1, &ons));
    }
}
