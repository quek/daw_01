//! **Raw を含まない曲は、錨が入る前 (main 5d77f06d) と同じに鳴る**: 割る・縮める・リンク・音程・逆再生・伸縮 mode・写して貼る・BPM の
//! 変更を重ねて、当時の詰め直しの写し ([`old`]) と中身が一致するかを見る。錨を main に入れた後は消してよい。

use super::raw_heads_tests::{Doc, raw_event, song, with_tempo};
use super::*;

/// main 5d77f06d の `rebase_take` / `mutate_audio_event_mapping_in_clip` / `rescale_raw_clips_for_bpm`。
mod old {
    use super::*;

    fn read_pos_at(e: &AudioEvent, beat: f64, native_fpb: f64) -> f64 {
        let rate = e.take_frames_per_beat(native_fpb);
        let pitch = crate::audio_render::pitch_factor(e.pitch_semitones);
        match e.stretch_mode {
            StretchMode::Raw => beat * native_fpb * pitch,
            StretchMode::Repitch => beat * rate * pitch,
            StretchMode::Stretch => {
                let mut markers = e.beat_markers.clone();
                markers.sort_by(|a, b| a.locked_beat.total_cmp(&b.locked_beat));
                crate::audio_render::warp_source_frame(beat, &markers).map_or(beat * rate, |sf| sf - e.source_start_frames as f64)
            }
            StretchMode::Slice => {
                let trigger = |o: u64| o as f64 / rate;
                let mut onsets = e.onsets.clone();
                onsets.sort_unstable();
                match onsets.iter().rposition(|&o| trigger(o) <= beat) {
                    Some(k) => {
                        let read = onsets[k] as f64 + (beat - trigger(onsets[k])) * native_fpb * pitch;
                        onsets.get(k + 1).map_or(read, |&next| read.min(next as f64))
                    }
                    None if onsets.is_empty() => beat * native_fpb * pitch,
                    None => beat * rate,
                }
            }
        }
    }

    fn rebase_onsets(e: &mut AudioEvent, shift: u64, new_window: u64) {
        if e.onsets.is_empty() {
            return;
        }
        let inside_slice = e.onsets.iter().any(|&o| o <= shift);
        let mut kept: Vec<u64> = e.onsets.iter().filter(|&&o| o >= shift && o - shift < new_window).map(|&o| o - shift).collect();
        kept.sort_unstable();
        if inside_slice && kept.first() != Some(&0) {
            kept.insert(0, 0);
        }
        e.onsets = kept;
    }

    fn rebase_take(e: &mut AudioEvent, native_fpb: f64) {
        if e.take_head_beats == 0.0 && e.take_tail_beats == 0.0 {
            return;
        }
        let head = e.take_head_beats;
        let window = e.source_window_frames();
        let win = window as f64;
        let p0 = read_pos_at(e, head, native_fpb).clamp(0.0, win);
        let p1 = read_pos_at(e, head + e.event_length_beats, native_fpb).clamp(p0, win);
        let (shift, end) = (p0.round() as u64, (p1.round() as u64).min(window));
        let new_window = end.saturating_sub(shift).max(1).min(window.saturating_sub(shift).max(1));
        let old_start = e.source_start_frames;
        e.source_start_frames = if e.reversed { old_start + window.saturating_sub(shift + new_window) } else { old_start + shift };
        e.source_end_frames = e.source_start_frames + new_window;
        rebase_onsets(e, shift, new_window);
        let (ds, dw) = (i128::from(e.source_start_frames) - i128::from(old_start), i128::from(new_window) - i128::from(window));
        for m in &mut e.beat_markers {
            m.locked_beat -= head;
            if e.reversed {
                m.source_frame = u64::try_from((i128::from(m.source_frame) + 2 * ds + dw).max(0)).unwrap_or(u64::MAX);
            }
        }
        (e.take_head_beats, e.take_tail_beats) = (0.0, 0.0);
    }

    pub(super) fn remap(song: &mut Song, targets: &[(ClipKey, Vec<usize>)], changes: impl Fn(&AudioEvent) -> bool, f: impl Fn(&mut AudioEvent)) {
        for (key, indices) in targets {
            let clip = song.clip_by_key(*key).unwrap();
            let (a, b) = clip.song_window();
            let at = |beat| crate::automation::beats_to_samples(song, 1_000_000, beat);
            let secs_per_beat = at(b).saturating_sub(at(a)) as f64 / 1e6 / clip.length_beats;
            let (id, fpb) = (clip.content_id, 48_000.0 * secs_per_beat);
            let Some(ClipContent::Audio(audio)) = song.clip_contents.get_mut(&id) else { panic!("audio") };
            edit_runs(&mut audio.events, indices, |e| {
                if changes(e) {
                    rebase_take(e, fpb);
                    f(e);
                }
            });
        }
    }
}

/// 拍と fade は端数まで、素材の位置は丸めの 1 frame まで同じか。
fn assert_same_song(what: &str, new: &Song, old: &Song) {
    let plain = |song: &Song| {
        let mut song = song.clone();
        for clip in song.tracks.iter_mut().flat_map(Track::all_clips_mut) {
            assert!(clip.raw_heads.is_empty(), "{what}: Raw の無い曲に錨が付いた");
        }
        song.clip_contents.clear();
        song
    };
    assert_eq!(plain(new).tracks, plain(old).tracks, "{what}: クリップ");
    assert_eq!(new.clip_contents.len(), old.clip_contents.len(), "{what}");
    let near = |a: u64, b: u64| a.abs_diff(b) <= 1;
    for (id, content) in &new.clip_contents {
        let (Some(a), Some(b)) = (content.audio_events(), old.clip_contents[id].audio_events()) else { continue };
        assert_eq!(a.len(), b.len(), "{what}");
        for (a, b) in a.iter().zip(b) {
            let mut b = b.clone();
            let beats = |x: f64, y: f64| (x - y).abs() < 1e-9;
            let same = near(a.source_start_frames, b.source_start_frames)
                && near(a.source_end_frames, b.source_end_frames)
                && a.onsets.len() == b.onsets.len()
                && a.onsets.iter().zip(&b.onsets).all(|(&x, &y)| near(x, y))
                && a.beat_markers.len() == b.beat_markers.len()
                && a.beat_markers.iter().zip(&b.beat_markers).all(|(x, y)| x.source_frame.abs_diff(y.source_frame) <= 2 && beats(x.locked_beat, y.locked_beat))
                && beats(a.take_head_beats, b.take_head_beats)
                && beats(a.take_tail_beats, b.take_tail_beats);
            (b.source_start_frames, b.source_end_frames, b.onsets, b.beat_markers) =
                (a.source_start_frames, a.source_end_frames, a.onsets.clone(), a.beat_markers.clone());
            (b.take_head_beats, b.take_tail_beats) = (a.take_head_beats, a.take_tail_beats);
            assert!(same && *a == b, "{what}: 中身 {id:?}\n 今 {a:?}\n 前 {:?}", old.clip_contents[id].audio_events());
        }
    }
}

fn both((now, before): (&mut Song, &mut Song), f: &mut dyn FnMut(&mut Song)) {
    f(now);
    f(before);
}

/// 種から決まる整数の列。
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
    }
}

#[test]
fn raw_を含まない曲は_編集を重ねても錨が入る前と同じ() {
    const MODES: [StretchMode; 3] = [StretchMode::Stretch, StretchMode::Repitch, StretchMode::Slice];
    let mut remapped = 0;
    for seed in 1..3_000_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut event = AudioEvent {
            stretch_mode: MODES[rng.below(3)],
            source_start_frames: 0,
            // 曲のテンポより速い / 同じ / 遅い素材。
            source_end_frames: [96_000, 192_000, 300_000][rng.below(3)],
            pitch_semitones: [0.0, 0.0, 7.0, -12.0][rng.below(4)],
            reversed: rng.below(4) == 0,
            ..raw_event()
        };
        event.onsets = (0..8).map(|i| i * event.source_end_frames / 8).collect();
        if rng.below(4) == 0 {
            let mark = |source_frame, locked_beat| BeatMarker { source_frame, locked_beat };
            event.beat_markers = vec![mark(0, 0.0), mark(event.source_end_frames / 3, 4.0), mark(event.source_end_frames, 8.0)];
        }
        let mut base = song(event, 48_000);
        base.tracks[0].clips[0].start_beat = 8.0;
        if rng.below(3) == 0 {
            base = with_tempo(base, &[(0.0, 100.0), (11.0, 60.0), (30.0, 150.0)], AutomationCurve::Linear);
        }
        let cell = Clip { id: 90, start_beat: 0.0, ..base.tracks[0].clips[0].clone() };
        base.tracks[0].put_session_clip(SessionClip { scene_id: 1, clip: cell, launch: LaunchSettings::default() });
        let mut now = Doc::new(base);
        let mut before = now.song.clone();
        let mut log = format!("種 {seed}");
        let mut far = 100.0;
        for _ in 0..10 {
            let clips: Vec<Clip> = now.song.tracks[0].all_clips().cloned().collect();
            let clip = &clips[rng.below(clips.len())];
            let key = ClipKey { track_id: 1, clip_id: clip.id };
            let is_cell = now.song.is_session_clip(key);
            let (start, len) = (clip.start_beat, clip.length_beats);
            let kind = rng.below(9);
            log += &format!(" / {kind} @{}", clip.id);
            match kind {
                0 if !is_cell && len > 0.5 => {
                    let at = start + len * (0.2 + 0.1 * rng.below(6) as f64);
                    both((&mut now.song, &mut before), &mut |s| drop(s.split_clip(key, &[at])));
                }
                1 if len > 0.5 => {
                    let at = clip.content_offset_beats + len * 0.4;
                    both((&mut now.song, &mut before), &mut |s| s.cut_clip_contents(&[(key, vec![at])]));
                }
                2 if !is_cell && len > 0.5 => {
                    let left = rng.below(2) == 0;
                    let by = len * 0.3;
                    both((&mut now.song, &mut before), &mut |s| {
                        s.trim_clip(key, |c| {
                            if left {
                                c.start_beat += by;
                                c.content_offset_beats += by;
                            }
                            c.length_beats -= by;
                        });
                    });
                }
                3 if !is_cell => {
                    // リンクした写し。
                    both((&mut now.song, &mut before), &mut |s| {
                        let id = s.tracks[0].next_clip_id.max(100);
                        s.tracks[0].next_clip_id = id + 1;
                        s.place_clip(1, Clip { id, start_beat: far, ..clip.clone() });
                    });
                    far += 12.0;
                }
                4 if !is_cell => {
                    // クリップボードを通した、別の中身の写し。
                    let mut pasted = now.song.clip_contents[&clip.content_id].clone();
                    let old = before.clip_contents[&clip.content_id].clone();
                    if let ClipContent::Audio(a) = &mut pasted {
                        sanitize_audio_events(&mut a.events);
                    }
                    let mut contents = [pasted, old].into_iter();
                    both((&mut now.song, &mut before), &mut |s| {
                        let content_id = s.alloc_content(contents.next().unwrap(), String::new());
                        let id = s.tracks[0].next_clip_id.max(100);
                        s.tracks[0].next_clip_id = id + 1;
                        s.place_clip(1, Clip { id, start_beat: far, content_id, ..clip.clone() });
                    });
                    far += 12.0;
                }
                5 => {
                    let bpm = [60.0, 97.0, 120.0, 181.0][rng.below(4)];
                    now.song.set_bpm(bpm);
                    // Raw が無ければ、main は BPM を書き換えるだけ。
                    before.bpm = bpm;
                    before.tracks.iter_mut().flat_map(|t| &mut t.clips).for_each(|c| c.tempo_stop = None);
                }
                _ => {
                    let shown = shown_indices(now.song.clip_contents[&clip.content_id].audio_events().unwrap(), clip.content_window());
                    let targets = vec![(key, shown)];
                    let semitones = [-12.0, -5.0, 0.0, 7.0, 12.0][rng.below(5)];
                    let mode = MODES[rng.below(3)];
                    let what = rng.below(4);
                    let changes = |e: &AudioEvent| match what {
                        0 => true,
                        1 => e.stretch_mode != mode,
                        _ => e.pitch_semitones != semitones,
                    };
                    let f = |e: &mut AudioEvent| match what {
                        0 => e.reversed = !e.reversed,
                        1 => e.stretch_mode = mode,
                        _ => e.pitch_semitones = semitones,
                    };
                    log += &format!(" ({what} {semitones} {mode:?})");
                    now.song.remap_audio_events(&targets, changes, f);
                    old::remap(&mut before, &targets, changes, f);
                    remapped += 1;
                }
            }
            now.settle();
            assert_same_song(&log, &now.song, &before);
        }
    }
    assert!(remapped > 5_000, "{remapped}");
}
