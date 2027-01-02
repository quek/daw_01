//! **Raw を含まない曲は、錨が入る前 (main 5d77f06d) と同じに鳴る**: 割る・縮める・リンク・音程・逆再生・伸縮 mode・写して貼る・BPM の
//! 変更を重ねて、当時の詰め直しの写し ([`old`]) と中身が一致するかを見る。**Raw を含む曲は、main で鳴っていた所が、同じ時刻に同じ素材で
//! 鳴る** (わざと変えた所は、そのテストの説明に理由を書く)。錨を main に入れた後は消してよい。

use super::raw_heads_tests::{Doc, raw_event, song, with_tempo};
use super::{event_window::TimedEvent, *};

/// 曲の拍 `from` から `secs` 秒後の拍。
fn beat_after(tempo: &crate::audio_render::TempoMap<'_>, from: f64, secs: f64) -> f64 {
    let (mut lo, mut hi) = (from, from + secs * 10.0);
    for _ in 0..50 {
        let mid = (lo + hi) / 2.0;
        if tempo.seconds_between(from, mid) < secs { lo = mid } else { hi = mid }
    }
    (lo + hi) / 2.0
}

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

    /// 全部 Raw の中身と、それを見るクリップとセルの窓を、丸ごと伸縮する。
    pub(super) fn set_bpm(song: &mut Song, bpm: f32) {
        let ratio = f64::from(bpm) / f64::from(std::mem::replace(&mut song.bpm, bpm));
        let mut raw = Vec::new();
        for (&id, content) in &mut song.clip_contents {
            if let ClipContent::Audio(a) = content
                && a.events.iter().all(|e| e.stretch_mode == StretchMode::Raw)
            {
                a.events.iter_mut().for_each(|e| e.scale_beats(ratio));
                raw.push(id);
            }
        }
        let rescale = |clip: &mut Clip, room: f64| {
            let whole = (clip.length_beats + clip.tempo_hidden_beats()) * ratio;
            clip.content_offset_beats *= ratio;
            clip.length_beats = whole.min(room);
            clip.tempo_stop = (!at_or_after(room, whole)).then(|| TempoStop { end: clip.content_window().1, hidden: whole - room });
        };
        let track = &mut song.tracks[0];
        for i in 0..track.clips.len() {
            let room = track.next_clip_head(track.clips[i].start_beat) - track.clips[i].start_beat;
            if raw.contains(&track.clips[i].content_id) {
                rescale(&mut track.clips[i], room);
            }
        }
        track.session_clips.iter_mut().filter(|c| raw.contains(&c.clip.content_id)).for_each(|c| rescale(&mut c.clip, f64::INFINITY));
    }

    /// クリップが、窓の頭から `secs` 秒後に鳴らす素材。元の速さで読む音は、頭の隠れた拍 × そこでのテンポから、実時間で進む。
    pub(super) fn heard(song: &Song, tempo: &crate::audio_render::TempoMap<'_>, clip: &Clip, secs: f64) -> Option<f64> {
        let now = beat_after(tempo, clip.start_beat, secs);
        let (beat, (lo, hi)) = (clip.song_to_content_beat(now), clip.content_window());
        let e = song.clip_contents[&clip.content_id].audio_events()?.iter().find(|e| (lo..hi).contains(&beat) && e.start() <= beat && beat < e.end())?;
        let head = clip.content_to_song_beat(e.start());
        if !e.reads_in_real_time() {
            let mut spans = Vec::new();
            crate::audio_render::event_wave_spans(e, 48_000, tempo, head, None, &mut spans);
            return crate::audio_render::source_frame_at_beat(&spans, beat - e.start());
        }
        let hidden = e.take_head_beats * tempo.seconds_between(head, head + 1e-6) * 1e6;
        let pos = (hidden + tempo.seconds_between(head, now)) * e.raw_rate(48_000);
        (pos < e.source_window_frames() as f64).then(|| e.frame_at(pos))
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
        // warp marker は、当時は Stretch だけが読み (今は Repitch と Slice も読む)、逆再生の片では素材の頭に届いた所で伸縮がずれた
        // ので、marker のある曲は、順に読む Stretch のまま (今の動きは `audio_take` の検査が見る)。
        let marked = rng.below(4) == 0;
        if marked {
            (event.stretch_mode, event.reversed) = (StretchMode::Stretch, false);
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
                    let mode = if marked { StretchMode::Stretch } else { MODES[rng.below(3)] };
                    // Repitch の片は、mode を替えるときだけ同じ。移調と逆再生は、錨が入る前は移調が 2 度掛かって速さが変わり、片の続きの素材も
                    // 捨てていた (`audio_take::tests` が正しい動きを見る)。marker のある曲は、逆再生もしない。
                    let tape = targets[0].1.iter().any(|&i| now.song.clip_contents[&clip.content_id].audio_events().unwrap()[i].stretch_mode == StretchMode::Repitch);
                    let what = if tape { 1 } else { rng.below(4).max(usize::from(marked)) };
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

/// Slice に替えた後の、切れ目探し (`detect_onsets_for_clip` と同じ口。素材の 9,000 frame ごとに立ち上がりがある)。切れ目は、鳴らす向きに
/// 読んだ位置。
fn detect_onsets(song: &mut Song, key: ClipKey) {
    let clip = song.clip_by_key(key).unwrap().clone();
    let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&clip.content_id) else { panic!("audio") };
    let shown = shown_indices(&a.events, clip.content_window());
    edit_runs(&mut a.events, &shown, |e| {
        if e.stretch_mode == StretchMode::Slice && e.onsets.is_empty() {
            let grid = (e.source_start_frames.next_multiple_of(9_000)..e.source_end_frames).step_by(9_000);
            let read = |f| if e.reversed { e.source_end_frames - 1 - f } else { f - e.source_start_frames };
            let mut onsets: Vec<u64> = std::iter::once(0).chain(grid.map(read)).collect();
            onsets.sort_unstable();
            onsets.dedup();
            e.onsets = onsets;
        }
    });
}

/// BPM を変えた前後で、Raw の音を見せるクリップとセルが、窓の頭から同じ秒数の所で同じ素材を鳴らすか (片方の窓が先に終わるまで)。
fn assert_raw_heard_the_same(what: &str, was: &Song, now: &Song) {
    let heard = |song: &Song, clip: &Clip| {
        let tempo = crate::audio_render::TempoMap::from_song(song);
        let drawn = super::raw_heads_tests::Drawn::of(song, &tempo, clip);
        let secs = clip.length_beats * 60.0 / f64::from(song.bpm);
        let at = |t: f64| drawn.at(clip.content_window().0 + t * f64::from(song.bpm) / 60.0);
        (0..).map(|i| 0.013 + 0.037 * f64::from(i)).take_while(|t| *t < secs - 0.01).map(at).collect::<Vec<_>>()
    };
    for clip in was.tracks[0].all_clips() {
        let events = was.clip_contents[&clip.content_id].audio_events().unwrap();
        if shown_indices(events, clip.content_window()).into_iter().any(|i| events[i].stretch_mode != StretchMode::Raw) {
            continue;
        }
        let after = now.clip_by_key(ClipKey { track_id: 1, clip_id: clip.id }).unwrap();
        let (a, b) = (heard(was, clip), heard(now, after));
        // 鳴り終わりは、丸めの分だけずれる。
        let last = a.iter().rposition(Option::is_some).unwrap_or(0);
        for (i, (a, b)) in a.iter().zip(&b).enumerate() {
            let ends = a.is_none() || i >= last;
            assert!(ends || a.zip(*b).is_some_and(|(a, b)| (a - b).abs() < 100.0), "{what}\nクリップ {} の {i} 番目: {a:?} → {b:?}\n{after:?}\n{:?}", clip.id, now.clip_contents[&after.content_id]);
        }
    }
}

/// 割る・別々のセルへ移す・リンクした写しをセルに置く・BPM を変える・移調・逆再生・Slice への切り替えを、テンポカーブの上でも重ねて、
/// どのクリップとセルも、窓の頭から同じ秒数の所で main と同じ素材を鳴らすか。main で無音の所 (鳴り終わった後) は、今は鳴ってもよい:
/// セルの長さは BPM で変えず、移調で速く読むようになった片は、隠れていた続きまで鳴らす。
///
/// main からわざと変えた所は、比べない:
/// - テンポカーブの上では、割った後ろの片 (main は継ぎ目で飛んだ) と、BPM の変更 (main は曲線があっても窓を BPM の比で伸縮した。同じに
///   するが、鳴る所のテンポは変わらないので、片の頭の素材が main では飛ぶ)。
/// - 音程を下げた、割っていない音の逆再生 (main は、鳴っていなかった先の素材から鳴らした。割った片と同じに、鳴っていた所を逆に鳴らす)。
/// - 割ってから移調した片 (戻した片も) の、その後の逆再生と Slice への切り替え。main は移調するとき隠れた続きを捨てたので、上げた片は途中で鳴り終わり、
///   切れ目は移調する前の間隔で並んだ。いまは続きまで鳴らすので、移調してから割った片と同じに、鳴っている所を逆に・その間隔で鳴らす。
/// - クリップの途中で素材が鳴り終わる音の Slice への切り替え (main は、残った素材をクリップの終わりまで引き伸ばして並べた。いまは鳴って
///   いた間隔のまま並べ、足りない所は無音)。
/// - 続きの片から始まるクリップの音を、頭から見せているリンク先で移調したとき (main は、続きの片から始まるクリップの頭の素材が、移調した
///   分だけ飛んだ。いまは、どのリンク先も自分の頭の素材を保つ)。
/// - 一部だけを Slice にした中身の BPM の変更 (main は Raw の片の拍を変えず、頭の素材が飛んだ)。代わりに、変える前の自分と比べる。
#[test]
fn raw_の音は_main_と同じ時刻に同じ素材で鳴る() {
    let (mut compared, mut cells, mut slices, mut turned) = (0, 0, 0, 0);
    for seed in 1..4_000_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let curved = rng.below(3) == 0;
        let mut base = song(AudioEvent { source_start_frames: 0, source_end_frames: 192_000, ..raw_event() }, 48_000);
        if curved {
            base = with_tempo(base, &[(0.0, 60.0), (4.0, 120.0), (9.0, 90.0)], [AutomationCurve::Hold, AutomationCurve::Linear][rng.below(2)]);
            let secs = RawTempos::of(&base).for_clip(false).seconds_between(0.0, 8.0);
            let ClipContent::Audio(a) = base.clip_contents.get_mut(&base.tracks[0].clips[0].content_id).unwrap() else { panic!("audio") };
            a.events[0].source_end_frames = (secs * 48_000.0) as u64;
        }
        let mut now = Doc::new(base);
        let mut before = now.song.clone();
        let mut log = format!("種 {seed} 曲線 {curved}");
        let mut scene = 1;
        for _ in 0..7 {
            let clips: Vec<Clip> = now.song.tracks[0].all_clips().cloned().collect();
            let clip = &clips[rng.below(clips.len())];
            let key = ClipKey { track_id: 1, clip_id: clip.id };
            let is_cell = now.song.is_session_clip(key);
            let kind = rng.below(8);
            let events = now.song.clip_contents[&clip.content_id].audio_events().unwrap().to_vec();
            let shown = shown_indices(&events, clip.content_window());
            // セルの長さは BPM で変えないので、main とは見えている片が違うことがある。そのときは、片を選ぶ編集を掛けない。
            let old = before.clip_by_key(key).unwrap();
            let same_shown = shown_indices(before.clip_contents[&old.content_id].audio_events().unwrap(), old.content_window()) == shown;
            let raw = same_shown && shown.iter().all(|&i| events[i].stretch_mode == StretchMode::Raw);
            let hidden = |e: &AudioEvent| e.take_head_beats + e.take_tail_beats;
            let (unplayed, keeps_more) = {
                let c = before.clip_by_key(key).unwrap();
                let tempo = crate::audio_render::TempoMap::from_song(&before);
                let old = before.clip_contents[&c.content_id].audio_events().unwrap();
                // main の片が、移調してあるか・移調したことがあるか (移調したときの速さで窓が詰めてある)。
                let repitched = |e: &AudioEvent| {
                    let head = c.content_to_song_beat(e.start());
                    let whole = tempo.seconds_between(head, head + e.event_length_beats) * (1.0 + hidden(e) / e.event_length_beats);
                    e.pitch_semitones != 0.0 || (e.source_window_frames() as f64 / 48_000.0 / whole - 1.0).abs() > 0.02
                };
                // main に、隠れた所の無い、音程を下げた片があるか / 移調で捨てた続きを、いまは持っている片があるか。
                (
                    same_shown && shown.iter().any(|&i| old[i].pitch_semitones < 0.0 && hidden(&old[i]) < 0.1),
                    same_shown && shown.iter().any(|&i| repitched(&old[i]) && hidden(&events[i]) > hidden(&old[i]) + 0.1),
                )
            };
            // 同じ中身を、これから替える続きの片の途中から見せている、別のクリップがあるか。
            let linked_from_middle = clips.iter().any(|c| {
                let first = shown_indices(&events, c.content_window()).first().copied();
                c.id != clip.id && c.content_id == clip.content_id && first.is_some_and(|i| shown.contains(&i) && shown[0] != i)
            });
            // クリップの終わりより先に、main の素材が鳴り終わるか。
            let runs_out = {
                let (tempo, c) = (crate::audio_render::TempoMap::from_song(&before), before.clip_by_key(key).unwrap());
                let secs = tempo.seconds_between(c.start_beat, c.start_beat + c.length_beats);
                old::heard(&before, &tempo, c, secs - 0.01).is_none()
            };
            let mut remap = |what: usize, semitones: f32| {
                // 同じ種類の編集を、同じ見えている片に。
                let apply = |e: &mut AudioEvent| match what {
                    0 => e.reversed = !e.reversed,
                    1 => (e.stretch_mode, e.onsets) = (StretchMode::Slice, Vec::new()),
                    _ => e.pitch_semitones = semitones,
                };
                let changes = |e: &AudioEvent| match what {
                    0 => true,
                    1 => e.stretch_mode != StretchMode::Slice,
                    _ => e.pitch_semitones != semitones,
                };
                now.song.remap_audio_events(&[(key, shown.clone())], changes, apply);
                let old = before.clip_by_key(key).unwrap().clone();
                let old_shown = shown_indices(before.clip_contents[&old.content_id].audio_events().unwrap(), old.content_window());
                old::remap(&mut before, &[(key, old_shown)], changes, apply);
            };
            match kind {
                0 | 1 if !is_cell && clip.length_beats > 0.5 => {
                    let part = 0.2 + 0.1 * rng.below(6) as f64;
                    let cut = |s: &mut Song| {
                        let c = s.clip_by_key(key).unwrap();
                        let at = c.start_beat + c.length_beats * part;
                        s.split_clip(key, &[at]);
                    };
                    both((&mut now.song, &mut before), &mut |s| cut(s));
                    log += &format!(" / 割る @{} {part}", clip.id);
                }
                2 if !is_cell && !curved => {
                    // 中身を共有したまま、セルへ移す。
                    both((&mut now.song, &mut before), &mut |s| {
                        let (moved, _) = s.tracks[0].remove_clip_by_id(key.clip_id).unwrap();
                        s.tracks[0].put_session_clip(SessionClip { scene_id: scene, clip: Clip { start_beat: 0.0, ..moved }, launch: LaunchSettings::default() });
                    });
                    scene += 1;
                    log += &format!(" / セルへ @{}", clip.id);
                }
                3 if !curved => {
                    both((&mut now.song, &mut before), &mut |s| {
                        let id = s.tracks[0].next_clip_id.max(100);
                        s.tracks[0].next_clip_id = id + 1;
                        let copy = Clip { id, start_beat: 0.0, ..s.clip_by_key(key).unwrap().clone() };
                        s.tracks[0].put_session_clip(SessionClip { scene_id: scene, clip: copy, launch: LaunchSettings::default() });
                    });
                    scene += 1;
                    log += &format!(" / 写す @{}", clip.id);
                }
                4 if !curved => {
                    let bpm = [60.0, 97.0, 120.0, 181.0][rng.below(4)];
                    let was = now.song.clone();
                    now.edit(|s| s.set_bpm(bpm));
                    log += &format!(" / BPM {bpm}");
                    assert_raw_heard_the_same(&log, &was, &now.song);
                    let mixed = |c: &ClipContent| c.audio_events().is_some_and(|e| {
                        e.iter().any(|e| e.stretch_mode == StretchMode::Raw) && e.iter().any(|e| e.stretch_mode != StretchMode::Raw)
                    });
                    if before.clip_contents.values().any(mixed) {
                        break;
                    }
                    old::set_bpm(&mut before, bpm);
                }
                5 if raw && !unplayed && !keeps_more => {
                    remap(0, 0.0);
                    turned += 1;
                    log += &format!(" / 逆 @{}", clip.id);
                }
                6 if raw && !runs_out && !keeps_more => {
                    remap(1, 0.0);
                    slices += 1;
                    log += &format!(" / Slice @{}", clip.id);
                }
                7 if raw && !linked_from_middle => {
                    let semitones = [-12.0, 0.0, 12.0][rng.below(3)];
                    remap(2, semitones);
                    log += &format!(" / 音程 {semitones} @{}", clip.id);
                }
                _ => continue,
            }
            now.settle();
            both((&mut now.song, &mut before), &mut |s| {
                if s.clip_by_key(key).is_some() {
                    detect_onsets(s, key);
                }
            });
            now.settle();
            let tempo = crate::audio_render::TempoMap::from_song(&now.song);
            for was in before.tracks[0].all_clips() {
                let key = ClipKey { track_id: 1, clip_id: was.id };
                let clip = now.song.clip_by_key(key).unwrap();
                if curved && was.start_beat > 0.0 {
                    continue;
                }
                let drawn = super::raw_heads_tests::Drawn::of(&now.song, &tempo, clip);
                let ends = |c: &Clip| tempo.seconds_between(c.start_beat, c.start_beat + c.length_beats);
                let until = ends(was).min(ends(clip)) - 0.01;
                for secs in (0..).map(|i| 0.013 + 0.037 * f64::from(i)).take_while(|t| *t < until) {
                    let Some(want) = old::heard(&before, &tempo, was, secs) else { continue };
                    let beat = clip.song_to_content_beat(beat_after(&tempo, clip.start_beat, secs));
                    let got = drawn.at(beat);
                    // 鳴り終わりと切れ目の、丸めの分の時刻のずれ。
                    let edge = || [-0.004, 0.004].iter().any(|d| old::heard(&before, &tempo, was, secs + d).is_none_or(|n| (n - want).abs() > 800.0));
                    assert!(got.is_some_and(|got| (got - want).abs() < 100.0) || edge(), "{log}\nクリップ {} の {secs} 秒: 今 {got:?} / main {want}\n今 {clip:?}\n{:?}\n前 {was:?}\n{:?}", was.id, now.song.clip_contents[&clip.content_id], before.clip_contents[&was.content_id]);
                    compared += 1;
                    cells += usize::from(now.song.is_session_clip(key));
                }
            }
        }
    }
    assert!(compared > 100_000 && cells > 30_000 && slices > 500 && turned > 500, "{compared} {cells} {slices} {turned}");
}
