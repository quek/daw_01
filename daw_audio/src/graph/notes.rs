//! 1 ブロックのノートを集めて、トラックの MIDI バスに置く ([`NoteBlock::collect`])。
//!
//! ノート起点の変調は、そのブロックのノートを、値面を作る前に知る必要がある。該当するトラックのノートだけを先に集め
//! ([`run_modulation`])、描くとき ([`NoteBlock::settle`]) はそれをそのまま使う。集めると発音台帳が進むので、1 ブロックに
//! 1 回しか集めない。

use common::model::Song;
use common::song_index::SongIndex;

use super::step::{BlockEvents, FlushNotes};
use super::Schedule;
use crate::chord_audition::{ChordAuditionPlan, sort_bus};
use crate::engine_shared::RecordingLanes;
use crate::launcher::{RowSourceTable, RowTimeSource};
use crate::mixer::TrackScratch;
use crate::mod_tick::{ModTickRunner, TickInputs};
use crate::pitch_map::PitchMap;
use crate::sequencer::{NoteClock, NoteTransition, TimedNoteEvent};

/// ノートを集めるのに使う、ブロックの曲の側。
#[derive(Clone, Copy)]
pub struct NoteBlock<'a> {
    pub song: Option<&'a Song>,
    /// `song` と同じ snapshot の索引。
    pub index: &'a SongIndex,
    pub playing: bool,
    pub frames: u32,
    pub clock: NoteClock,
    /// 曲の移調量 (半音)。追従しないトラックでは 0 として扱う (実効的な追従は祖先グループまで辿った値を索引が持つ)。
    pub transpose: i32,
    pub chord_audition: Option<&'a ChordAuditionPlan>,
    pub events: BlockEvents<'a>,
}

/// 先に集めたノート ([`TrackScratch::collected`])。
#[derive(Clone, Copy)]
pub struct Collected {
    /// どのブロックの物か ([`BlockEvents::number`])。
    pub number: u64,
    /// バスの頭にある、止める予約と弾いたノートの数。
    head: usize,
}

impl<'a> NoteBlock<'a> {
    /// トラック `track` (行 `row`) のこのブロックのノートを、MIDI バスに揃える。先に集めてあれば、その後に弾いたノートだけを
    /// 足す。
    pub fn settle(&self, track: u32, row: RowTimeSource, scratch: &mut TrackScratch) {
        match scratch.collected.filter(|c| c.number == self.events.number) {
            Some(Collected { head, .. }) => {
                scratch.collected = None;
                let before = scratch.midi_bus_a.len();
                self.push_live(track, scratch);
                // 弾いたノートの続きへ (弾いた順のまま、シーケンサーのノートより前)。
                let bus = &mut scratch.midi_bus_a;
                let added = bus.len() - before;
                bus[head.min(before)..].rotate_right(added);
            }
            None => {
                self.collect(track, row, scratch);
            }
        }
        for ev in &scratch.midi_bus_a {
            scratch.state.latest.hear(ev, &self.clock);
        }
    }

    /// 描く前に集めておく。同じブロックで何度呼んでも、集めるのは 1 回。
    fn collect_ahead(&self, track: u32, row: RowTimeSource, scratch: &mut TrackScratch) {
        let number = self.events.number;
        if scratch.collected.is_none_or(|c| c.number != number) {
            let head = self.collect(track, row, scratch);
            scratch.collected = Some(Collected { number, head });
        }
    }

    /// 戻り値 = [`Collected::head`]。
    ///
    /// RT 安全: `midi_bus_a` の容量 (`MAX_EVENTS`) を超える分は捨てる (再確保しない)。供給元は各々 `MAX_EVENTS` 以下だが、
    /// 合算は超えうる。止める予約だけは捨てず、次のブロックへ残す。
    fn collect(&self, track: u32, row: RowTimeSource, scratch: &mut TrackScratch) -> usize {
        if scratch.collected.take().is_some() {
            // 集めた後に捨てられたブロック (Stop / seek / pool の停止)。その Off をここで届け、始まったはずのノートは台帳ごと
            // 止めて、続いていれば鳴らし直させる。
            scratch.midi_bus_a.retain_mut(|ev| {
                ev.time = 0;
                matches!(ev.event, NoteTransition::Off { .. })
            });
            crate::mixer::queue_notes_off(scratch);
        } else {
            scratch.midi_bus_a.clear();
        }
        match self.events.flush_notes {
            FlushNotes::Keep => {}
            // 曲のコードの試聴は、曲の拍で鳴っている。
            FlushNotes::Wrapped if row.head.cell_clip_id().is_some() => scratch.chord_audition.release_all(),
            FlushNotes::Wrapped | FlushNotes::All => crate::mixer::queue_notes_off(scratch),
        }
        if self.events.clear_ledger {
            scratch.state.active_notes.clear();
        }
        let room = scratch.midi_bus_a.capacity() - scratch.midi_bus_a.len();
        let offs = &mut scratch.state.pending_offs;
        for (note_id, key) in offs.drain(..offs.len().min(room)) {
            // stuck note flush。 note-on と同じ note_id を載せる (CLAP / VST3 は id 一致で
            // voice を探す。 `0` にすると Surge XT 等で止まらない)。
            scratch.midi_bus_a.push(TimedNoteEvent { time: 0, event: NoteTransition::Off { note_id, key } });
        }
        // r.md #157: 再生中のコードの試聴の止める予約 (一括消音 / 試聴トラックの差し替え)。積めない分は次の buffer へ。
        crate::chord_audition::drain_release(&mut scratch.chord_audition, &mut scratch.midi_bus_a);
        // 鍵盤プレビューの note (`ProjectRt::push_preview`)。transport に関係なく frame 0 で注入する (instrument dispatch は
        // playing で gate されないので停止中でも発音する)。
        self.push_played(track, self.events.previews, scratch);
        self.push_live(track, scratch);
        // ここまでは全部 frame 0 で、積んだ順に届ける (同じ鍵を弾いて離した On → Off を並べ替えない)。
        let head = scratch.midi_bus_a.len();
        if !self.playing {
            return head;
        }
        let NoteClock { beat, bpm, sample_rate, .. } = self.clock;
        crate::launcher::render::collect_row_midi(
            self.song,
            self.index,
            track,
            row,
            sample_rate,
            beat,
            bpm,
            self.frames,
            self.pitch(track),
            self.events.ends_at,
            &mut scratch.midi_bus_a,
            &mut scratch.state.active_notes,
        );
        // r.md #157: 再生中のコードの試聴 (live だけ計画がある。試聴トラックの行にコードの On / Off を足す)。
        if let Some(plan) = self.chord_audition.filter(|p| p.track_id.is_some() && p.track_id == self.track_id(track)) {
            crate::chord_audition::emit_into_bus(plan, scratch, beat, bpm, sample_rate, self.frames, self.transpose_of(track));
            sort_bus(&mut scratch.midi_bus_a[head..]);
        }
        debug_assert!(scratch.midi_bus_a.is_sorted_by_key(|e| e.time), "時刻順");
        head
    }

    fn push_live(&self, track: u32, scratch: &mut TrackScratch) {
        self.push_played(track, self.events.live.map_or(&[][..], |l| l.notes()), scratch);
    }

    /// `track` 番目のトラックの id。
    fn track_id(&self, track: u32) -> Option<u32> {
        self.song?.tracks.get(track as usize).map(|t| t.id)
    }

    /// `notes` のうち、`track` 番目のトラック宛てのノートを積む。
    fn push_played(&self, track: u32, notes: &[(u32, NoteTransition)], scratch: &mut TrackScratch) {
        if notes.is_empty() {
            return;
        }
        let Some(id) = self.track_id(track) else { return };
        let bus = &mut scratch.midi_bus_a;
        for &(_, event) in notes.iter().filter(|&&(t, _)| t == id) {
            if bus.len() < bus.capacity() {
                bus.push(TimedNoteEvent { time: 0, event });
            }
        }
    }

    /// トラック `track` に効く移調量。
    fn transpose_of(&self, track: u32) -> i32 {
        if self.index.follows_transpose(track as usize) { self.transpose } else { 0 }
    }

    /// r.md #157: 書いた音 → 鳴らす音 (コードトラックへの追従 → 移調)。追従の実効モードは索引に焼いてある。
    pub fn pitch(&self, track: u32) -> PitchMap<'a> {
        let transpose = self.transpose_of(track);
        match self.song {
            Some(song) => PitchMap::for_track(song, self.index, track as usize, transpose),
            None => transpose.into(),
        }
    }
}

/// ブロック `block` の変調の値面を作る (行の供給元が決まった後、描く前)。live と書き出しが共有する。
///
/// ノート起点のソースがある曲では、そのトラックのノートを先に集める。前のブロックを描き終えていること
/// (`ProjectRt::waits_for_rendered`)。無い曲では `scratch` を使わない (空でよい)。
#[allow(clippy::too_many_arguments)]
pub fn run_modulation(
    runner: &mut ModTickRunner,
    song: &Song,
    schedule: &Schedule,
    env_of_slot: &[u16],
    scratch: &mut [TrackScratch],
    rows: &RowSourceTable,
    recording_lanes: &RecordingLanes,
    mut block: NoteBlock<'_>,
) {
    let NoteBlock { index, frames, clock, .. } = block;
    let reads_notes = runner.plan.reads_notes();
    let inputs = TickInputs {
        follower_hists: &schedule.follower_hists,
        env_of_slot,
        scratch: &[],
        collected: None,
        recording_lanes: Some(recording_lanes),
    };
    let mut run = |frames, inputs| runner.run_buffer(song, index, rows, clock.first_sample, frames, clock.sample_rate, inputs);
    if !reads_notes {
        return run(frames, inputs);
    }
    // 曲の移調も変調で動く。効くのはブロックの頭の値で、そこまでの刻みはこのブロックのノートを使わない。
    run(1, TickInputs { scratch, ..inputs });
    block.transpose =
        crate::automation::resolve_song_transpose(song, index.song_store(song), clock.beat, recording_lanes, runner.plane());
    for node in &runner.plan.nodes {
        if node.kind.is_per_note()
            && let Some(at) = index.track_pos(node.owner_track_id)
            && let Ok(track) = u32::try_from(at)
            && schedule.graph.process_job(track).is_some()
            && let Some(s) = scratch.get_mut(at)
        {
            block.collect_ahead(track, rows.track_rows(at).track(), s);
        }
    }
    runner.run_buffer(
        song,
        index,
        rows,
        clock.first_sample,
        frames,
        clock.sample_rate,
        TickInputs { scratch, collected: Some((block.events.number, clock)), ..inputs },
    );
}

#[cfg(test)]
mod tests {
    use common::model::{Clip, ClipContent, MidiContent, Note, Track};

    use super::*;
    use crate::graph::step::LiveNotes;

    const FRAMES: u32 = 256;

    fn song() -> Song {
        let mut song = Song::default();
        song.tracks.push(Track { id: 1, ..Track::default() });
        let mut midi = MidiContent::default();
        for k in 0..8 {
            let (id, probability) = (midi.alloc_note_id(), common::model::FULL_NOTE_PROBABILITY);
            let start_beat = 0.02 * f64::from(k);
            midi.notes.push(Note { id, start_beat, duration_beats: 0.015, pitch: 60 + k as u8, velocity: 100, muted: false, probability, feel: Default::default() });
        }
        let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
        song.place_clip(1, Clip { length_beats: 4.0, content_id, ..Clip::default() });
        song
    }

    fn block<'a>(song: &'a Song, index: &'a SongIndex, k: u64, events: BlockEvents<'a>) -> NoteBlock<'a> {
        let first_sample = k * u64::from(FRAMES);
        let clock = NoteClock { first_sample, beat: first_sample as f64 / 24_000.0, wrapped: Default::default(), bpm: 120.0, sample_rate: 48_000 };
        let events = BlockEvents { number: k, ..events };
        NoteBlock { song: Some(song), index, playing: true, frames: FRAMES, clock, transpose: 0, chord_audition: None, events }
    }

    fn notes(s: &TrackScratch) -> Vec<(u32, bool, u8)> {
        let note = |e: &TimedNoteEvent| match e.event {
            NoteTransition::On { key, .. } => (e.time, true, key),
            NoteTransition::Off { key, .. } => (e.time, false, key),
        };
        s.midi_bus_a.iter().map(note).collect()
    }

    /// 先に集めたブロックも、描くときに集めたブロックと同じノートを 1 回だけ鳴らす。集めた後に弾いたノートも足される。
    #[test]
    fn 先に集めても鳴るノートは同じ() {
        let song = song();
        let index = SongIndex::build(&song);
        let live = LiveNotes::with_capacity(4);
        // 1 ブロックの間に弾いて離す。
        for event in [NoteTransition::On { note_id: 900, key: 90, velocity: 1.0 }, NoteTransition::Off { note_id: 900, key: 90 }] {
            // SAFETY: このテストだけが読み書きする。
            unsafe { live.push(1, event) };
        }
        let (mut ahead, mut direct) = (TrackScratch::new(), TrackScratch::new());
        let mut heard = 0;
        for k in 0..20 {
            // 途中で止める (そこでも弾く)。
            let playing = k < 18;
            let events = BlockEvents { live: matches!(k, 3 | 19).then_some(&live), flush_notes: if k == 18 { FlushNotes::All } else { FlushNotes::Keep }, ..BlockEvents::default() };
            let drawn = NoteBlock { playing, ..block(&song, &index, k, events) };
            let planned = BlockEvents { live: None, ..drawn.events };
            NoteBlock { events: planned, ..drawn }.collect_ahead(0, RowTimeSource::default(), &mut ahead);
            drawn.settle(0, RowTimeSource::default(), &mut ahead);
            drawn.settle(0, RowTimeSource::default(), &mut direct);
            assert_eq!(notes(&ahead), notes(&direct), "ブロック {k}");
            assert_eq!(ahead.state.latest.anchor, direct.state.latest.anchor, "ブロック {k}");
            if events.live.is_some() {
                let played: Vec<_> = notes(&ahead).into_iter().filter(|n| n.2 == 90).collect();
                assert_eq!(played, [(0, true, 90), (0, false, 90)], "ブロック {k}: 弾いた順");
            }
            heard += notes(&ahead).iter().filter(|n| n.1).count();
        }
        assert_eq!(heard, 10);
    }

    /// 集めた後にブロックが捨てられても、そこにあった note-off は次のブロックで届き、始まったはずのノートは続きから鳴る。
    #[test]
    fn 捨てたブロックのノートは次で届く() {
        let song = song();
        let index = SongIndex::build(&song);
        let mut s = TrackScratch::new();
        block(&song, &index, 0, BlockEvents::default()).settle(0, RowTimeSource::default(), &mut s);
        assert_eq!(notes(&s), [(0, true, 60)]);
        // 60 の Off (360 サンプル目) と 61 の On (480 サンプル目) を集めたまま捨てる。
        block(&song, &index, 1, BlockEvents::default()).collect_ahead(0, RowTimeSource::default(), &mut s);
        assert_eq!(notes(&s), [(104, false, 60), (224, true, 61)], "前提");
        block(&song, &index, 2, BlockEvents::default()).settle(0, RowTimeSource::default(), &mut s);
        assert_eq!(notes(&s)[..3], [(0, false, 60), (0, false, 61), (0, true, 61)]);
    }

    #[cfg(feature = "rt-assert")]
    #[test]
    fn 先に集めるのは確保しない() {
        let song = song();
        let index = SongIndex::build(&song);
        let mut s = TrackScratch::new();
        for k in 0..20 {
            assert_no_alloc::assert_no_alloc(|| {
                let block = block(&song, &index, k, BlockEvents::default());
                block.collect_ahead(0, RowTimeSource::default(), &mut s);
                block.settle(0, RowTimeSource::default(), &mut s);
            });
        }
    }
}
