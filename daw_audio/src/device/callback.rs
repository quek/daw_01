//! デバイスのコールバックが呼ぶ **たった 1 つの入口** ([`EngineCallback`])。
//!
//! OS 標準 (cpal) / ASIO / 合成のどの backend も、自分の形式の buffer を「入力 = planar f32」「出力 = stereo
//! interleave f32」に直してここを呼ぶだけ。描画 (`OutputRenderer`)・入力の取り出し・`mute_output`・
//! RT スケジューリングの確認 (MMCSS / rtkit) は backend ごとに書かない (`docs/plan_audio_io.md`「描画の入口は 1 つ」。
//! Linux の OS 標準が開くときに昇格の結果を待つのは別の話 — `super::system` の `settle_realtime`)。
//!
//! [`EngineCallback`] は stream より長生きする: backend は [`CallbackSlot`] を借りるだけなので、ドライバー側の
//! 変更で stream を組み直しても、engine・録音の取り出し口・時計はそのまま続く。
//!
//! RT: 確保・ブロックするロック・I/O をしない (slot は `try_lock` — 取れなければ無音)。

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::audio_device::ChannelRange;
use common::process_data::MAX_FRAMES;

use super::input::{InputBlock, InputTap};
use crate::engine::EngineShared;
use crate::output_render::OutputRenderer;

/// 出力は常に stereo (デバイスのどの ch へ置くかは backend の仕事)。
pub const OUT_CHANNELS: usize = 2;

/// backend から見たコールバックの中身。本番は [`EngineCallback`] だけ (backend の検査が engine 抜きで
/// 入出力を確かめられるように、型ではなく口で受ける)。
pub trait DeviceCallback: Send {
    /// 引数は [`run`] と同じ。RT で呼ばれる。
    fn process(&mut self, input: &[f32], stride: usize, out: &mut [f32], pre_mute: Option<&mut [f32]>);
}

/// stream が借りるコールバックの置き場。空 (`None`) の間と、取り合いになった回は無音を出す。
pub type CallbackSlot = Arc<Mutex<Option<Box<dyn DeviceCallback>>>>;

/// backend のコールバックから呼ぶ。`input` は planar (`stride` 個ずつ、使っている入力 ch の数ぶん)、`out` は
/// stereo interleave (`frames * 2`)。`pre_mute` を渡すと、`mute_output` で消す前の出力を写す (合成の loopback)。
///
/// 戻り値: engine が描いたか。`false` = コールバックがまだ置かれていない / 取り合いになった回で、無音を出した
/// (engine の時計は進んでいない)。
pub fn run(slot: &CallbackSlot, input: &[f32], stride: usize, out: &mut [f32], pre_mute: Option<&mut [f32]>) -> bool {
    // stream の組み直しは古い stream を止め切ってから行うので、取り合いは起きない (起きても無音で抜ける)。
    if let Ok(mut guard) = slot.try_lock()
        && let Some(cb) = guard.as_mut()
    {
        cb.process(input, stride, out, pre_mute);
        return true;
    }
    out.fill(0.0);
    if let Some(copy) = pre_mute {
        copy.fill(0.0);
    }
    false
}

pub struct EngineCallback {
    stage: OutputRenderer,
    tap: Box<dyn InputTap>,
    engine_shared: Arc<EngineShared>,
    /// `AudioSession::mute_output`: 描いた後、デバイスへ渡す直前に無音へ差し替える (メーター / scope は描画の中で
    /// 既に書かれているので、検査は値を読める)。
    mute_output: bool,
    /// backend が渡してくる入力 ch (stream を組み直しても変えない)。
    channels: ChannelRange,
    /// コールバックに届いたフレームの通し番号 (`super::input` の時計)。
    device_frame: u64,
    /// RT スケジューリングを確かめ済みのスレッド (stream を組み直すとコールバックのスレッドが替わる)。
    rt_thread: u64,
}

impl EngineCallback {
    pub fn new(
        stage: OutputRenderer,
        tap: Box<dyn InputTap>,
        engine_shared: Arc<EngineShared>,
        mute_output: bool,
        channels: ChannelRange,
    ) -> Self {
        Self { stage, tap, engine_shared, mute_output, channels, device_frame: 0, rt_thread: 0 }
    }
}

impl DeviceCallback for EngineCallback {
    fn process(&mut self, input: &[f32], stride: usize, out: &mut [f32], pre_mute: Option<&mut [f32]>) {
        self.check_rt_thread();
        let frames = out.len() / OUT_CHANNELS;
        let whole = InputBlock::new(input, stride, frames, self.channels, self.device_frame);
        // デバイスの 1 回が `MAX_FRAMES` を超えるときは割って描く (engine の作業場は `MAX_FRAMES` ぶん)。長さを揃えて
        // 割る — 描き溜めたブロックの長さが次の回と食い違うと、モニターの入力が揃わない。
        let part = frames.div_ceil(frames.div_ceil(MAX_FRAMES).max(1));
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(part);
            let block = whole.part(done, n);
            self.stage.render(&mut out[done * OUT_CHANNELS..(done + n) * OUT_CHANNELS], block);
            // 録音の取り出しは描画の後 (`InputTap` の順番の保証)。
            self.tap.capture(&block);
            self.device_frame += n as u64;
            done += n;
        }
        if let Some(copy) = pre_mute {
            let n = copy.len().min(out.len());
            copy[..n].copy_from_slice(&out[..n]);
        }
        if self.mute_output {
            out.fill(0.0);
        }
    }
}

impl EngineCallback {
    /// E (plan §5): コールバックのスレッドが RT スケジューリングに入っているかを確かめる (スレッドごとに 1 回)。
    /// Windows は MMCSS "Pro Audio" に自分で入れる (RT 優先度の方針を自プロセスに持つため、backend の内部対応とは
    /// 独立に。ドライバーが既に入れているスレッド — ASIO で普通 — は失敗に数えない)。Linux は cpal が rtkit で
    /// 入れたかを見るだけ (RT の中から rtkit に頼まない — `common::rt_thread` の module doc)。入っていなければ flag に
    /// 立て、notify thread が 1 回だけ warn する (RT では tracing 禁止)。
    fn check_rt_thread(&mut self) {
        let thread = common::rt_thread::current_thread_id();
        if thread == self.rt_thread {
            return;
        }
        self.rt_thread = thread;
        if common::rt_thread::check_callback_thread() == common::rt_thread::CallbackRt::NotRealtime {
            self.engine_shared.rt_join_failed.store(true, Ordering::Release);
        }
    }
}
