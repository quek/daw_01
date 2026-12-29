//! 位置が跳ぶ所 (ループの端・count-in の終わり・停止・テンポの変更) の、セルの時計・モニターする入力・クリック。

use super::loop_turns::{play_to_split, set_loop};
use super::*;
use crate::device::input::{DeviceIo, InputBlock};
use common::audio_device::ChannelRange;
use common::model::{MonitorMode, TrackInput};

/// `n` フレームのコールバック 1 回。
fn callback_of(p: &mut Player, n: usize, io: DeviceIo<'_>) {
    p.dev.process_buffer(&p.bridge, &p.scope, &p.device_scope, SR, n, io);
}

/// 1 回より短いループは割らずに端を越えて描く。セルの時計は、越えて描いた分も進む。
#[test]
fn 一回より短いループでもセルは自分の長さで回る() {
    let dir = bounce_temp_dir("edges_cell");
    for (name, tempo) in [("一定", &[][..]), ("坂", &[(0.0, 120.0), (16.0, 121.0)][..])] {
        let song = bar_song(&dir, 120.0, tempo, true);
        let mut p = player(&format!("edges_cell_{}", tempo.len()), &dir, &song, &DeviceLatencies::new(), None);
        p.run(4);
        // 1 周 200 サンプル (1 回は 256)。
        set_loop(&mut p, 5.0, 5.0 + 200.0 / 24_000.0);
        let start = p.project().tempo_map.beat_to_samples(5.0, SR);
        p.shared.pending_seek.store(start, Ordering::Release);
        let out: Vec<f32> = p.listen(900).into_iter().map(|x| x.0).collect();
        let hits = onsets(&out);
        assert!(hits.len() >= 2, "{name}: 前提: 2 度は鳴る {hits:?}");
        let gap = (hits[1].0 - hits[0].0) as f64;
        assert!((gap - 96_000.0).abs() < 1_500.0, "{name}: 4 拍のセルの 1 周が {gap} サンプル");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 入力をモニターするトラックの曲を、0.1〜0.13 拍のループで鳴らす。
fn monitoring(tag: &str, dir: &std::path::Path, runners: Option<u32>) -> Player {
    let mut song = bar_song(dir, 120.0, &[], false);
    let t = &mut song.tracks[0];
    t.input = TrackInput::AudioMono { channel: 0 };
    t.monitor = MonitorMode::On;
    let mut p = player(tag, dir, &song, &DeviceLatencies::new(), runners);
    // モニターするのは、前に出ている曲だけ。
    p.dev.shared.scope_project.store(KEY.0, Ordering::Release);
    p.run(4);
    set_loop(&mut p, 0.1, 0.13);
    p
}

/// 割れた回の途中まで出した所で閉じても、後ろの断片のモニターの手が留まったままにならない。
#[test]
fn 割れた回の途中で閉じても手は残らない() {
    let dir = bounce_temp_dir("edges_close");
    let mut p = monitoring("edges_close", &dir, Some(2));
    play_to_split(&mut p, 0);
    // 回の長さが揺れる環境。
    p.project().pipe.period.1 = 0;
    callback_of(&mut p, 8, DeviceIo::NONE);
    let pipe = &p.project().pipe;
    let held = (pipe.play + 1..pipe.next).any(|q| pipe.slot(q).rest > 0 && !pipe.slot(q).live.held.is_empty());
    assert!(pipe.offset > 0 && held, "前提: 前半の途中で、後半は入力を待っている");
    p.dev.cancel_all();
    let until = Instant::now() + Duration::from_secs(2);
    while p.project().in_flight() {
        assert!(Instant::now() < until, "手が留まったまま");
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// ループの端で割れた回でも、モニターの音は入力の同じ位置から出る。
#[test]
fn 直列でも割れた回のモニターは入力とそろう() {
    let dir = bounce_temp_dir("edges_monitor");
    for runners in [None, Some(2)] {
        let mut p = monitoring(&format!("edges_monitor_{}", runners.is_some()), &dir, runners);
        let mut gain = None;
        for turn in 0..60_usize {
            #[allow(clippy::cast_precision_loss)]
            let input: Vec<f32> = (0..N).map(|k| 0.1 + 0.000_01 * (turn * N + k) as f32).collect();
            let block = InputBlock::new(&input, N, N, ChannelRange { first: 0, count: 1 }, (turn * N) as u64);
            callback_of(&mut p, N, DeviceIo { input: block, ..DeviceIo::NONE });
            std::thread::sleep(Duration::from_millis(1));
            if turn < 20 {
                continue;
            }
            for (k, ((got, _), sent)) in p.output().zip(&input).enumerate() {
                let g = *gain.get_or_insert(got / sent);
                assert!(g > 0.1 && (got / sent - g).abs() < 1e-3, "{runners:?}: {turn} 回目の {k} が {got} (入力 {sent}、倍率 {g})");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
