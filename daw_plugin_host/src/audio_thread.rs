//! いまプラグインの audio-thread として呼んでいるか (フォーマットに依らない)。CLAP の `thread_check` の応答と、
//! LV2 の log が「RT の中では書かない」を決めるのに使う。

use std::cell::Cell;

thread_local! {
    /// この thread がいまプラグインの audio-thread として呼んでいるか。[`as_audio_thread`] の中だけ `true`。
    static IS_AUDIO_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// プラグインの audio-thread の関数 (CLAP の `[audio-thread]` = `start_processing` / `stop_processing` / `reset` /
/// `process`、LV2 の `run`) を `f` で呼ぶ間だけ、呼んでいる thread を audio-thread と申告する。
///
/// `ext/thread-check.h`: audio-thread は特定の OS thread ではなく、host は 1 instance につき同時に 1 本だけと保証できれば
/// **main thread を含むどの thread を audio-thread と見なしてもよい** (thread pool で `process()` の thread が変わってもよい)。
/// その排他は呼び側の契約が持つ — `process()` は worker が 1 instance を同時に 1 本だけ回し、それ以外は worker を止めた
/// 区間 (`detach_and_quiesce`) か worker へ渡す前 (読み込み) に plugin-main thread から呼ぶ。worker だけを申告していた
/// ころは、その区間の `start_processing` で Surge XT が「wrong thread」を出していた。
///
/// 抜けるとき (unwind も) に入る前の値へ戻す (入れ子でも外側の申告を壊さない)。RT 安全: thread-local の読み書きだけ。
pub(crate) fn as_audio_thread<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IS_AUDIO_THREAD.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(IS_AUDIO_THREAD.with(|c| c.replace(true)));
    f()
}

/// いま [`as_audio_thread`] の中か (CLAP `thread_check` の応答と、LV2 log の RT 判定 — `crate::lv2`)。
pub(crate) fn is_audio_thread() -> bool {
    IS_AUDIO_THREAD.with(|c| c.get())
}
