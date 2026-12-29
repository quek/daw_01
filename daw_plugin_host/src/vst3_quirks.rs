//! 特定の VST3 プラグインの不具合を、ホストの側で避けるための例外。class id で見分ける。

use vst3::Steinberg::TUID;

/// Renoise Redux の class id (`VSTRRDXrenoise r`)。factory のクラスはこの 1 つだけ (1.4.5 で確認)。
const REDUX_CLASS_ID: [u8; 16] = *b"VSTRRDXrenoise r";

/// Redux に `ProcessSetup::maxSamplesPerBlock` として伝える値。
///
/// - いつ要るか: 伝えるのは常に。要るのは `libjack.so.0` を読めず ([`crate::plugin_env`])、Redux が自分のスレッド
///   (`DummyAudioDevice`) でも音を描くときだけ。読めていれば実際の最大長 (1024) でも壊れない (valgrind で範囲外の読み書き 0 件)。
/// - 何が起きるか: そのとき 1024 を伝えると、挿した直後にヒープが壊れ、daw_plugin_host ごと落ちる。内部のバッファを伝えた
///   長さへ縮めても、そのスレッドは縮む前の長さで書き続ける (2026-12-29、1.4.5 を valgrind で確認。`process()` を呼ばなくても起きる)。
/// - なぜ 8192 か: そのスレッドが 1 回に描く長さ (gdb で確認。Redux のログにも `MaxProcessingBlockSize: 8192` と出る)。
/// - 渡すのは上限の申告だけ。1 回に処理する長さも、ホストのバッファの大きさも変えない。
/// - 残る問題: 読めなかったとき、そのスレッドは `process()` と同じエンジンを排他なしに触るので、鳴らしているうちに落ちることは残る。
/// - いつ外すか: `libjack.so.0` が無くても `DummyAudioDevice` を使わない Redux が出たら、この例外を消す。
const REDUX_DECLARED_MAX_SAMPLES: u32 = 8192;

/// `setupProcessing` で伝える 1 回の処理の最大長。`max_frames` は実際に渡しうる最大長。
pub fn declared_max_samples(class_id: &TUID, max_frames: u32) -> i32 {
    let is_redux = class_id.iter().zip(&REDUX_CLASS_ID).all(|(a, b)| *a as u8 == *b);
    let declared = if is_redux { max_frames.max(REDUX_DECLARED_MAX_SAMPLES) } else { max_frames };
    declared as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_redux_is_told_a_larger_block() {
        let redux = REDUX_CLASS_ID.map(|b| b as _);
        assert_eq!(crate::vst3_scan::tuid_to_hex(&redux), "5653545252445872656E6F6973652072");
        assert_eq!(declared_max_samples(&redux, 1024), 8192);

        let mut other = redux;
        other[15] ^= 1;
        assert_eq!(declared_max_samples(&other, 1024), 1024);
    }
}
