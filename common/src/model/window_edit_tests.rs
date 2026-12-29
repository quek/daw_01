//! `window_edit`: クリップの窓に見えている片への編集は、**分割前に掛けてから分割したのと同じ**になり、
//! content を共有する反対側の窓の片には効かない。

use super::*;

const EPS: f64 = 1e-9;

/// 伸縮・移調・fade を持つ 4 拍の event (source 2 秒 @ 120 BPM を 4 拍に Repitch)。
fn take() -> AudioEvent {
    AudioEvent {
        id: 7,
        source_id: 1,
        event_length_beats: 4.0,
        source_start_frames: 12_000,
        source_end_frames: 108_000,
        stretch_mode: StretchMode::Repitch,
        pitch_semitones: 2.0,
        fade_in_beats: 0.5,
        fade_out_beats: 0.75,
        ..AudioEvent::default()
    }
}

const CUTS: [f64; 3] = [1.0, 2.25, 3.0];
/// 48 kHz @ 120 BPM の native rate。
const NATIVE_FPB: f64 = 24_000.0;

fn set_edge_fade(e: &mut AudioEvent, edge: FadeEdge, beats: f64) {
    e.set_fade(&e.fade().with_beats(edge, beats));
}

/// 位置・長さ・fade・take・写像が浮動小数の丸めを除いて同じか。
fn assert_same_pieces(label: &str, got: &[AudioEvent], want: &[AudioEvent]) {
    assert_eq!(got.len(), want.len(), "{label}: 片の数");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let close = |a: f64, b: f64| (a - b).abs() <= EPS;
        let (gf, wf) = (g.fade(), w.fade());
        assert!(
            close(gf.start_in_clip_beats, wf.start_in_clip_beats)
                && close(gf.len_beats, wf.len_beats)
                && close(gf.fade_in_beats, wf.fade_in_beats)
                && close(gf.fade_out_beats, wf.fade_out_beats)
                && close(gf.fade_in_lead_beats, wf.fade_in_lead_beats)
                && close(gf.fade_out_trail_beats, wf.fade_out_trail_beats)
                && close(g.take_head_beats, w.take_head_beats)
                && close(g.take_tail_beats, w.take_tail_beats),
            "{label}: 片 {i} の窓 / fade / take が違う\n got  {g:?}\n want {w:?}"
        );
        assert_eq!(g.material(), w.material(), "{label}: 片 {i} の中身 (写像・値) が違う");
    }
}

/// `edit` を 1 つの event に掛けてから割った片と、割った片のひと続きに掛けた片が一致する。
fn assert_edit_commutes_with_split(label: &str, edit: impl Fn(&mut AudioEvent)) {
    let mut edited = take();
    edit(&mut edited);
    let want = split_pieces(&edited, CUTS, 0.0);

    let mut got = split_pieces(&take(), CUTS, 0.0);
    let all: Vec<usize> = (0..got.len()).collect();
    assert_eq!(piece_runs(&got, &all), vec![all.clone()], "{label}: 割った片は 1 つのひと続き");
    edit_runs(&mut got, &all, &edit);
    assert_same_pieces(label, &got, &want);
}

#[test]
fn ひと続きの片への編集は分割前に掛けてから割ったのと同じ() {
    assert_edit_commutes_with_split("fade-in を端から掛け直す", |e| set_edge_fade(e, FadeEdge::In, 1.6));
    assert_edit_commutes_with_split("fade-out を端から掛け直す", |e| set_edge_fade(e, FadeEdge::Out, 2.9));
    assert_edit_commutes_with_split("gain", |e| e.gain_db = -6.0);
    // 写像を変える編集 (take を窓へ詰め直してから掛ける) もひと続き全体を 1 つの take として掛かる。
    assert_edit_commutes_with_split("逆再生", |e| {
        e.rebase_take(&|a, b| (b - a) * NATIVE_FPB, &RawReading { start: 0.0, shown: (e.take_head_beats, e.take_head_beats + e.event_length_beats), speed_after: 1.0, turns: true });
        e.reversed = true;
    });
    assert_edit_commutes_with_split("伸縮 mode", |e| {
        e.rebase_take(&|a, b| (b - a) * NATIVE_FPB, &RawReading { start: 0.0, shown: (e.take_head_beats, e.take_head_beats + e.event_length_beats), speed_after: 1.0, turns: false });
        e.stretch_mode = StretchMode::Raw;
    });
}

/// 対照: 片ごとに別々に掛けると (旧実装の「全 event に broadcast」) fade は切り口ごとに付き、逆再生は片ごとに
/// 読む向きが変わるので、分割前に掛けたのと一致しない (上のテストの比較器が違いを見分けること)。
#[test]
fn 対照_片ごとに掛けると分割前と一致しない() {
    let mut edited = take();
    set_edge_fade(&mut edited, FadeEdge::In, 1.6);
    let want = split_pieces(&edited, CUTS, 0.0);
    let mut per_piece = split_pieces(&take(), CUTS, 0.0);
    for e in &mut per_piece {
        set_edge_fade(e, FadeEdge::In, 1.6);
    }
    let same = std::panic::catch_unwind(|| assert_same_pieces("per piece", &per_piece, &want)).is_ok();
    assert!(!same, "片ごとの fade が分割前と区別できない");
}

#[test]
fn 窓に見えている片だけに効き_反対側の窓の片は変わらない() {
    // 1 つの content を [0, 2.25) と [2.25, 4) の 2 つの窓で見る (クリップの分割)。
    let pieces = split_pieces(&take(), [2.25], 0.0);
    let (left, right) = ((0.0, 2.25), (2.25, 4.0));
    assert_eq!(shown_indices(&pieces, left), vec![0]);
    assert_eq!(shown_indices(&pieces, right), vec![1]);

    let mut events = pieces.clone();
    let targets = shown_indices(&events, right);
    edit_runs(&mut events, &targets, |e| {
        set_edge_fade(e, FadeEdge::In, 0.5);
        e.gain_db = 3.0;
    });
    assert_eq!(events[0], pieces[0], "左の窓の片は 1 bit も変わらない");
    let f = events[1].fade();
    assert_eq!((f.fade_in_beats, f.fade_in_lead_beats), (0.5, 0.0), "fade は右の窓の片の端に付く");
    assert_eq!(events[1].gain_db, 3.0);
    assert_eq!((events[1].id, events[1].take_id), (pieces[1].id, pieces[1].take_id), "安定 id は変わらない");

    // 表示はひと続きから読む: 窓に 2 片並ぶと、fade-in は先頭の片、fade-out は末尾の片、長さは合計。
    let whole = split_pieces(&take(), CUTS, 0.0);
    let all: Vec<usize> = (0..whole.len()).collect();
    let shown = run_fade(&whole, &all).expect("fade");
    let original = take().fade();
    assert!((shown.len_beats - 4.0).abs() <= EPS);
    assert_eq!((shown.fade_in_beats, shown.fade_out_beats), (original.fade_in_beats, original.fade_out_beats));
}

/// Audio Editor では、窓に隠れた片も一緒に選べる。 fade は見えている端に付き、隠れた片は変わらない。
#[test]
fn 隠れた片ごと選んでも_fade_は見えている端に付く() {
    let key = ClipKey { track_id: 1, clip_id: 1 };
    let plain = AudioEvent { fade_in_beats: 0.0, fade_out_beats: 0.0, ..take() };
    let faded = |events: &[AudioEvent], window: (f64, f64), targets: &[usize], edge: FadeEdge| {
        let mut song = Song::default();
        let content = AudioContent { events: events.to_vec(), next_event_id: 20 };
        let content_id = song.alloc_content(ClipContent::Audio(content), String::new());
        let (content_offset_beats, length_beats) = (window.0, window.1 - window.0);
        let clip = Clip { id: 1, length_beats, content_offset_beats, content_id, ..Clip::default() };
        song.tracks = vec![Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Track::default() }];
        // 欄を引いている間は、値が何度も届く。
        for beats in [0.2, 0.5] {
            assert!(song.edit_clip_fades(key, targets, |f| f.with_beats(edge, beats)));
        }
        song.clip_contents[&content_id].audio_events().expect("audio").to_vec()
    };
    for (cuts, window, edge) in [
        (vec![2.0], (2.0, 4.0), FadeEdge::In),
        (vec![1.0, 2.0, 3.0], (2.5, 4.0), FadeEdge::In),
        (vec![2.0], (0.0, 1.5), FadeEdge::Out),
    ] {
        let events = split_pieces(&plain, cuts, 0.0);
        let all: Vec<usize> = (0..events.len()).collect();
        let now = faded(&events, window, &all, edge);
        for i in 0..60 {
            let at = window.0 + (f64::from(i) + 0.5) * (window.1 - window.0) / 60.0;
            let gain = now.iter().find(|e| (e.start()..e.end()).contains(&at)).map_or(0.0, |e| e.fade().gain_at(at - e.start()));
            let inward = if edge == FadeEdge::In { at - window.0 } else { window.1 - at };
            assert!((f64::from(gain) - (inward / 0.5).min(1.0)).abs() < 1e-5, "窓 {window:?} の拍 {at}: {gain}");
        }
        for i in all.iter().filter(|i| !shown_indices(&events, window).contains(i)) {
            assert_eq!(now[*i], events[*i], "窓 {window:?} に隠れた片 {i}");
        }
    }
    // 隠れた片だけを選んだら、その片の端に付く。
    let events = split_pieces(&plain, [2.0], 0.0);
    let now = faded(&events, (2.0, 4.0), &[0], FadeEdge::In);
    assert_eq!((now[0].start(), now[0].end(), now[0].fade().fade_in_beats), (0.0, 2.0, 0.5));
    assert_eq!(now[1], events[1]);
}

/// Auto-Crossfade は境界の片側でも鳴っていなければ何もしない — 跨ぐ片を切るだけ切って (履歴と dirty に残る
/// 編集) 何も掛けない、にならない。
#[test]
fn 片側が境界で鳴っていなければクロスフェードは切りも掛けもしない() {
    let mut song = Song::default();
    song.media.audio_sources.insert(
        1,
        AudioSource {
            path: AudioSourcePath::Absolute("C:/xfade.wav".into()),
            sample_rate: 48_000,
            channels: 1,
            frames: 480_000,
            original_bpm: None,
            root_key: None,
        },
    );
    // 前のクリップ [0, 2) の中身は窓の末尾を跨ぐ 4 拍の event、次のクリップ [2, 4) の中身は拍 1 から始まる (窓の頭は無音)。
    let prev = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![take()], next_event_id: 8 }), String::new());
    let late = AudioEvent { event_start_in_clip_beats: 1.0, event_length_beats: 1.0, ..take() };
    let next = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![late], next_event_id: 8 }), String::new());
    let clip = |id: u32, start: f64, content_id| Clip { id, start_beat: start, length_beats: 2.0, content_id, ..Clip::default() };
    song.tracks = vec![Track { id: 1, clips: vec![clip(1, 0.0, prev), clip(2, 2.0, next)], next_clip_id: 3, ..Track::default() }];
    let before = song.clone();
    let keys = (ClipKey { track_id: 1, clip_id: 1 }, ClipKey { track_id: 1, clip_id: 2 });
    assert_eq!(song.crossfade_adjacent(keys.0, keys.1, 0.25), Crossfade { applied: false, changed: false });
    assert_eq!(song, before, "跨ぐ片も切らない");
}

#[test]
fn 分割の片は元の_take_を継ぎ_写した片は別の_take_になる() {
    let mut content = AudioContent { events: vec![take()], next_event_id: 8 };
    let ids = content.split_events(|_| CUTS.to_vec(), 0.0);
    assert_eq!(ids.len(), 4);
    assert!(content.events.iter().all(|e| e.take_key() == 7), "全片が元の event の take");
    let copies: Vec<AudioEvent> = content.events[1..3].to_vec();
    let added = content.adopt_events(copies);
    let (a, b) = (&content.events[added[0]], &content.events[added[1]]);
    assert_ne!(a.take_key(), 7, "写した片は元と編集を共有しない");
    assert_eq!(a.take_key(), b.take_key(), "一緒に写した同じ take の片は同じ take のまま");
    assert!(event_window::joinable(a, b), "一緒に写した隣り合う片はつなげる");
}
