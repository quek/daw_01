//! ループの端で割った断片は、デバイスの 1 回の中身: 先読み・順番・札・フェードは回で数える。

use super::*;

/// follower の無い [`busy_song`] を、1 周 720 サンプル (3 回弱) のループで開く。
fn looping(tag: &str, dir: &std::path::Path, runners: Option<u32>, edit: impl Fn(&mut Song)) -> Player {
    let (mut song, latencies) = busy_song(dir);
    song.mod_sources.clear();
    edit(&mut song);
    let mut p = player(tag, dir, &song, &latencies, runners);
    p.run(4);
    set_loop(&mut p, 0.1, 0.13);
    p
}

/// `from` 拍から `to` 拍までをループして、頭から鳴らす。
pub(super) fn set_loop(p: &mut Player, from: f64, to: f64) {
    p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: from, end_beat: to };
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
}

/// 頭から `turns` 回の左の音 (無音で待っている回は飛ばす)。
fn heard(p: &mut Player, turns: usize) -> Vec<f32> {
    let (mut out, mut last) = (Vec::new(), 0);
    for _ in 0..turns {
        last = p.next_heard(last);
        out.extend(p.output().map(|(l, _)| l));
    }
    out
}

/// 描き溜めの先頭の回の断片の番号。
fn next_turn(p: &mut Player) -> Vec<u64> {
    let pipe = &p.project().pipe;
    let more = (pipe.play + 1..pipe.next).take_while(|&q| pipe.slot(q).rest > 0);
    (pipe.play..pipe.next).take(1).chain(more).collect()
}

/// 録音待機のトラックの手は、次の回に出す断片の全部を 1 回前から走らせる。先読みの深さも、断片の数でなく回で数える。
#[test]
fn 端で割れた回も_1_回前から全部走り先読みは浅くならない() {
    let dir = bounce_temp_dir("turns_held");
    let mut p = looping("turns_held", &dir, Some(2), |song| {
        song.tracks[0].armed = true;
        // セルのある曲 = 浅い先読み。
        let clip = song.tracks[0].clips[0].clone();
        let scene_id = song.push_scene();
        song.tracks[0].put_session_clip(common::model::SessionClip { scene_id, clip, launch: LaunchSettings::default() });
    });
    let mut split = 0;
    for k in 0..200 {
        p.run(1);
        let turn = next_turn(&mut p);
        split += usize::from(turn.len() > 1);
        let pipe = &p.project().pipe;
        assert!(!turn.is_empty(), "{k}: 先読みしている");
        let held: Vec<usize> = turn.iter().map(|&q| pipe.slot(q).live.held.len()).collect();
        assert!(held.iter().all(|h| *h == 0), "{k}: 次の回の断片で留めたままの手 {held:?}");
        let ready: usize = (pipe.play..pipe.next).map(|q| pipe.slot(q).frames).sum();
        assert!(ready >= 3 * N, "{k}: 描き溜めは {ready} フレーム (20ms = 3 回分のはず)");
    }
    assert!(split > 50, "前提: 割れた回がある ({split})");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 1 回より短いループでも、1 回に曲を何度も描かない。
#[test]
fn 極端に短いループでも_1_回に描くのは_2_ブロックまで() {
    let dir = bounce_temp_dir("turns_short");
    for (tag, varied) in [("turns_short", false), ("turns_short_varied", true)] {
        let mut p = looping(tag, &dir, None, |song| {
            if varied {
                let mut lane = AutomationLane::new(AutomationTarget::SongTempo, 120.0);
                lane.id = 1;
                lane.clips.push(curve_clip(song, 1, 4.0, &[(0.0, 120.0), (4.0, 130.0)]));
                song.song_lanes.push(lane);
            }
        });
        // 1 周 48 サンプル。
        set_loop(&mut p, 0.1, 0.102);
        for k in 0..100 {
            let before = p.project().pipe.next;
            p.callback();
            let blocks = p.project().pipe.next - before;
            assert!(blocks <= 2, "{tag}: {k} 回目に {blocks} ブロック描いた");
        }
        let at = p.shared.playhead.load(Ordering::Acquire);
        assert!(p.project().playing && (2_300..2_700).contains(&at), "{tag}: ループの中で鳴り続ける ({at})");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 次に出す回が割れた回になるまで鳴らす (`nth` 個は見送る)。戻り値 = 出した回の数。
pub(super) fn play_to_split(p: &mut Player, nth: usize) -> usize {
    let (mut last, mut seen) = (0, 0);
    for turn in 1.. {
        last = p.next_heard(last);
        seen += usize::from(next_turn(p).len() > 1);
        if seen > nth {
            return turn;
        }
    }
    unreachable!()
}

/// 折り返しの回に停止やシークが来たら、その回の終わりまでの音を [`FADE_MS`] で落とし切る。断片の長さで急に切らず、行き先の音も
/// その回には混ぜない。
#[test]
fn 折り返しの回で止めても飛んでもなめらかに落ちる() {
    let dir = bounce_temp_dir("turns_fade");
    let len = SR as usize * FADE_MS / 1000;
    let still = heard(&mut looping("turns_plain", &dir, Some(2), |_| {}), 40);
    // 何個目の割れた回かで、端の位置が変わる。
    for (seek, nth) in [false, true].into_iter().flat_map(|s| (0..4).map(move |n| (s, n))) {
        let mut p = looping(&format!("turns_{seek}_{nth}"), &dir, Some(2), |_| {});
        let turn = play_to_split(&mut p, nth);
        if seek {
            p.shared.pending_seek.store(20_000, Ordering::Release);
        } else {
            p.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
        }
        p.callback();
        let want = &still[turn * N..][..N];
        assert!(want.iter().any(|x| x.abs() > 0.05), "前提: 鳴っている");
        for (k, ((got, _), want)) in p.output().zip(want).enumerate() {
            let want = want * (1.0 - (k as f32 / len as f32).min(1.0));
            assert!((got - want).abs() < 1e-5, "シーク {seek}, 割れた回 {nth}: {k} サンプル目が {got} ({want} のはず)");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 間に合わなかった回は、出せた所の続きを、次の回の同じ所から出す。無音が挟まるだけで、音は欠けも重なりもしない。
#[test]
fn 間に合わなかった回の続きは次の回の同じ所から出る() {
    const TURNS: usize = 200;
    let dir = bounce_temp_dir("turns_late");
    let still = heard(&mut looping("turns_late_none", &dir, Some(2), |_| {}), TURNS);
    let mut p = looping("turns_late", &dir, Some(2), |_| {});
    p.next_heard(0);
    let mut split = 0;
    for (turn, want) in still.chunks(N).enumerate().skip(1) {
        // 1 つ目か 2 つ目の断片で間に合わない (割れていない回の 2 つ目は無い)。
        p.project().pipe.late.store(1 << (turn % 2), Ordering::Relaxed);
        p.callback();
        let mut got: Vec<f32> = p.output().map(|(l, _)| l).collect();
        let resume_at = p.project().pipe.resume_at;
        assert!(turn % 2 == 0 || p.dev.missed == (resume_at > 0), "{turn} 回目: 2 つ目で遅れたなら途中から");
        assert_eq!(got[resume_at..].iter().any(|x| *x != 0.0), !p.dev.missed, "{turn} 回目: 遅れた所からは無音");
        split += usize::from(resume_at > 0);
        p.project().pipe.late.store(0, Ordering::Relaxed);
        if p.dev.missed {
            p.callback();
            assert!(p.output().take(resume_at).all(|x| x.0 == 0.0), "{turn} 回目: 出し終えた所を二度鳴らす");
            got.iter_mut().zip(p.output()).for_each(|(sum, (l, _))| *sum += l);
        }
        assert_eq!(got.iter().zip(want).position(|(g, w)| g.to_bits() != w.to_bits()), None, "{turn} 回目");
    }
    assert!(split > 20, "前提: 回の途中でも遅れる ({split})");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 描く手が進行役しか居なくても、割れた回を挟んで鳴り続け、直列に描いた音と一致する。
#[test]
fn 進行役だけでも割れた回を描き切る() {
    let dir = bounce_temp_dir("turns_one");
    const BLOCKS: usize = 200;
    let serial = heard(&mut looping("turns_one_s", &dir, None, |_| {}), BLOCKS);
    assert!(serial.iter().any(|x| x.abs() > 0.1), "前提: 鳴っている");
    let mut p = looping("turns_one_1", &dir, Some(1), |_| {});
    let mut last = 0;
    for k in 0..BLOCKS {
        last = p.next_heard(last);
        assert!(!p.project().pipe.pool().unwrap().is_stalled(), "{k} 回目で止まった");
        let want = serial[k * N..][..N].iter();
        let diff = p.output().zip(want).position(|((got, _), want)| got.to_bits() != want.to_bits());
        assert_eq!(diff, None, "{k} 回目");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 拍ごとに、テンポ表の格子 (1/16 拍) から外れた所でテンポが変わる曲でも、クリックは拍ごとに 1 度だけ鳴る。
#[test]
fn テンポが格子から外れて変わってもクリックは拍ごとに_1_度だけ鳴る() {
    let dir = bounce_temp_dir("turns_click");
    for shift in [0.0, 0.004, 0.008, 0.012, 0.016, 0.02] {
        let mut tempo = vec![(0.0, 120.0)];
        for beat in 1..16 {
            let beat = f64::from(beat);
            let (low, high) = if beat % 2.0 == 1.0 { (90.0, 240.0) } else { (240.0, 90.0) };
            tempo.extend([(beat - 0.03 + shift, low), (beat - 0.029 + shift, high)]);
        }
        let mut song = bar_song(&dir, 120.0, &tempo, false);
        song.tracks[0].muted = true;
        let mut p = player(&format!("turns_click_{shift}"), &dir, &song, &DeviceLatencies::new(), None);
        p.run(4);
        p.shared.metronome_enabled.store(true, Ordering::Release);
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let mut out = Vec::new();
        while p.project().playhead_beats < 11.5 {
            p.callback();
            out.extend(p.output().map(|(l, _)| l));
        }
        let clicks: Vec<usize> = onsets(&out).into_iter().map(|x| x.0).collect();
        assert_eq!(clicks.len(), 12, "{shift}: 拍 0〜11 で 1 度ずつ {clicks:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
