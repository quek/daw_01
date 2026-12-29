//! 位置が跳ぶ所 (ループの端・count-in の終わり・停止・テンポの変更) の、セルの時計・モニターする入力・クリック。

use super::loop_turns::set_loop;
use super::*;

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
