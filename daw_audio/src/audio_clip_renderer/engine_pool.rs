//! 発音に、トラックの [`StretchEngine`] の置き場から 1 つを当てる。

use crate::stretch_engine::{StretchEngine, Voice};

/// エンジンに頼む出力の位置: 発音キーと、`el_start` (event の take 頭からの sample) で `u` 座標系
/// (`du` / その位置の `u`) がどこにあるか ([`StretchEngine::continues`] の引数)。
#[derive(Clone, Copy)]
pub(super) struct StreamAt {
    pub voice: Voice,
    pub el_start: u64,
    pub du: f64,
    pub u: f64,
}

/// pool から `at` の発音に対応するエンジンを **安定キーと出力位置で**引き当てる (RT)。
///
/// 1. その発音の **続き** を出せるエンジン (同じキーで出力位置と写像が連続)。 この buffer で既に
///    使われていても取る — 分割の前の片が buffer の途中で鳴り終えたエンジンを後ろの片がそのまま
///    引き継ぐ (続きとして連続しているので、同じ buffer で別の発音と取り合っていない)
/// 2. 同じキーで、直前の buffer に鳴っていなかったエンジン (= この発音の止まっていたストリーム。
///    今も鳴っている同じ素材の別の発音からは奪わない)
/// 3. 空きエンジン (まだどの発音も持っていない)
/// 4. 直前の buffer に鳴っていなかったエンジン (= 鳴り終わった発音の使い回し)
/// 5. この buffer で誰にも取られていないエンジン (取られた発音は次に鳴るとき prime し直す)
///
/// 無関係な編集で pool の並びが変わっても同じ実体に戻るので、発音中に prime し直さない。
/// `stamp` は buffer ごとの連番で、同じ buffer 内で 2 つの発音が同じエンジンを
/// 掴むのを防ぐ。 どれも取れなければ `None` (= degrade)。
/// RT-safe: 線形探索のみ (pool は最大 32)。
pub(super) fn acquire_engine(engines: &mut [StretchEngine], at: StreamAt, stamp: u64) -> Option<&mut StretchEngine> {
    let free = |e: &StretchEngine| !e.is_claimed(stamp);
    let idle = |e: &StretchEngine| free(e) && !e.was_claimed_before(stamp);
    let pick = engines
        .iter()
        .position(|e| e.continues(at.voice, at.el_start, at.du, at.u))
        .or_else(|| engines.iter().position(|e| e.stream_key() == Some(at.voice.key) && idle(e)))
        .or_else(|| engines.iter().position(|e| e.stream_key().is_none() && free(e)))
        .or_else(|| engines.iter().position(idle))
        .or_else(|| engines.iter().position(free))?;
    let engine = engines.get_mut(pick)?;
    engine.claim(stamp);
    Some(engine)
}
