//! 出力デバイスへ渡す 1 周期分を作る処理 ([`OutputRenderer::render`])。呼ぶのはデバイスのコールバックだけ。
//!
//! 先のブロックを描き溜めるのは engine の側 (`engine::pipeline`、`docs/plan_anticipative_render.md`)。ここは出来た音に
//! panic の declick を掛けて interleave し、負荷・音切れ・idle park を数える。
//!
//! RT: 確保・ロック・I/O をしない。

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::audio_bridge::AudioBridgeHandle;
use common::metrics_bridge::MetricsBridgeHandle;
use common::scope_bridge::ScopeBridgeHandle;

use crate::device::clock::ClockFit;
use crate::device::input::{DeviceIo, InputBlock};
use crate::engine::{self, DeviceRt, SharedState};

/// 1 周期分を描く状態一式 (もとは CPAL クロージャが捕まえていたもの)。
pub(crate) struct OutputRenderer {
    pub(crate) local: DeviceRt,
    shared: Arc<SharedState>,
    bridge: Arc<AudioBridgeHandle>,
    metrics: Arc<MetricsBridgeHandle>,
    scope: Arc<ScopeBridgeHandle>,
    device_scope: Arc<common::device_scope_bridge::DeviceScopeBridgeHandle>,
    session_sample_rate: u32,
    channels: usize,
    // panic-button master declick (詳細は `crate::panic_declick_gain`)。
    // `declick_t` = samples since the envelope started (`None` = inactive).
    // `declick_released_at` = the `declick_t` at which the fade-in began.
    declick_fade_out: u64,
    declick_fade_in: u64,
    declick_max_hold: u64,
    declick_t: Option<u64>,
    declick_released_at: Option<u64>,
    // resource monitor (r.md #3): DSP load average の EMA 状態。
    dsp_load_ema: f32,
    /// コールバックの時刻から当てる、デバイスのフレームの時刻。
    clock: ClockFit,
    // r.md #49: アイドル park に入るまでの連続無音サンプル数。
    idle_park_samples: u64,
}

impl OutputRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        local: DeviceRt,
        shared: Arc<SharedState>,
        bridge: Arc<AudioBridgeHandle>,
        metrics: Arc<MetricsBridgeHandle>,
        scope: Arc<ScopeBridgeHandle>,
        device_scope: Arc<common::device_scope_bridge::DeviceScopeBridgeHandle>,
        session_sample_rate: u32,
        channels: usize,
    ) -> Self {
        // panic-button master declick. `AudioCommand::Panic` sets
        // `shared.panic_declick`; the renderer consumes that edge and fades the
        // master out, then HOLDS it at zero until `AudioCommand::PanicRelease`
        // (`shared.panic_release`) arrives — which daw_gui sends only once the
        // plugin host has actually finished `ReinitAllPlugins` (reply
        // `PluginsReinitDone`). A `declick_max_hold` safety auto-releases if
        // the reply never comes (plugin-host hang) so the master can't get stuck.
        let sr64 = u64::from(session_sample_rate);
        Self {
            local,
            shared,
            bridge,
            metrics,
            scope,
            device_scope,
            session_sample_rate,
            channels,
            declick_fade_out: (sr64 * 5 / 1000).max(1), // 5 ms
            declick_fade_in: (sr64 * 20 / 1000).max(1), // 20 ms
            declick_max_hold: sr64 * 2,                 // 2 s safety
            declick_t: None,
            declick_released_at: None,
            dsp_load_ema: 0.0,
            clock: ClockFit::new(session_sample_rate),
            idle_park_samples: sr64 * engine::IDLE_PARK_DELAY_SECS,
        }
    }

    /// 1 周期分 (`data.len() / channels` フレーム、`MAX_FRAMES` を超えた分は無音) を `data` (interleave) へ描く。
    ///
    /// `input` = 同じ回に届いたデバイスの入力 (`device_frame` は、このブロックの先頭がデバイスへ渡る時点の番号でもある)。
    pub(crate) fn render(&mut self, data: &mut [f32], input: InputBlock<'_>) {
        // resource monitor (r.md #3): 描く処理全体の時間を測る。 plugin 処理は worker pool でブロッキング同期
        // されるため、 この区間に plugin 負荷が含まれる。 `Instant::now()` は RT 許容。
        let cb_start = std::time::Instant::now();
        let cb_ns = common::mono_time::now_ns();
        let channels = self.channels;
        let sr = self.session_sample_rate;
        let frames = (data.len() / channels).min(common::process_data::MAX_FRAMES);
        self.local.render_ahead = self.shared.render_ahead_wanted.load(Ordering::Relaxed);
        let io = DeviceIo {
            input,
            out_frame: input.device_frame(),
            input_latency_frames: self.shared.input_latency_frames.load(Ordering::Relaxed),
            output_latency_frames: self.shared.output_latency_frames.load(Ordering::Relaxed),
            clock: self.clock.observe(cb_ns, input.device_frame(), frames),
        };
        self.local.process_buffer(&self.bridge, &self.scope, &self.device_scope, sr, frames, io);
        self.metrics.set_render_ahead(self.local.is_ahead());

        // consume the panic edge to (re)start the master
        // declick envelope at sample 0 of this buffer.
        if self.shared.panic_declick.swap(false, Ordering::AcqRel) {
            self.declick_t = Some(0);
            self.declick_released_at = None;
            // 前のパニックの、上限で開けた後に届いた解除を持ち越さない (持ち越すと、初期化の前に開く)。
            self.shared.panic_release.store(false, Ordering::Release);
        }
        // Once the fade-out is done and we're holding at zero, release
        // (begin the fade-in) when daw_gui signals the reinit finished,
        // or when the safety hold cap is hit (reply never arrived).
        if let Some(t) = self.declick_t
            && self.declick_released_at.is_none()
            && t >= self.declick_fade_out
            && (self.shared.panic_release.swap(false, Ordering::AcqRel)
                || t >= self.declick_fade_out + self.declick_max_hold)
        {
            self.declick_released_at = Some(t);
        }

        // Interleave master_l/r into the device buffer, applying
        // the panic declick envelope when active (master gain は
        // render_master_buffer 内で適用済み — live/export 統一 §5)。
        // Lanes beyond stereo on the device are zeroed.
        for (i, out) in data.chunks_exact_mut(channels).take(frames).enumerate() {
            let dg = match self.declick_t {
                Some(t) => crate::panic_declick_gain(
                    t + i as u64,
                    self.declick_fade_out,
                    self.declick_fade_in,
                    self.declick_released_at,
                ),
                None => 1.0,
            };
            out[0] = self.local.master_l[i] * dg;
            if channels > 1 {
                out[1] = self.local.master_r[i] * dg;
            }
            for s in &mut out[2.min(channels)..] {
                *s = 0.0;
            }
        }
        // Advance the envelope; clear it once the fade-in has finished
        // so the master returns to full gain.
        if let Some(t) = self.declick_t {
            let next = t + frames as u64;
            self.declick_t = match self.declick_released_at {
                Some(r) if next >= r + self.declick_fade_in => None,
                _ => Some(next),
            };
        }
        for s in &mut data[frames * channels..] {
            *s = 0.0;
        }

        // r.md #49 のアイドル判定用「実際にデバイスへ出す音の無音判定」。
        // メーター表示の測定点 (`render_master_buffer` 直後) とは目的が違うので共有しない
        // (park してよいかはメトロノームを含むスピーカーへ出る音で決める)。
        let (peak_l, peak_r) = crate::block_peaks_stereo(data, channels);

        // resource monitor (r.md #3): DSP load を publish。 load = 処理時間 ÷ バッファ周期。
        let metrics = &self.metrics;
        let elapsed = cb_start.elapsed().as_secs_f32();
        let load = common::metrics_bridge::dsp_load(elapsed, frames as u32, sr);
        metrics.observe_dsp_load_peak(load);
        metrics.observe_load_hist(load);
        crate::publish_graph_profile(self.local.worker.as_deref(), metrics);
        self.dsp_load_ema = common::metrics_bridge::ema(self.dsp_load_ema, load, 0.1);
        metrics.set_dsp_load_avg(self.dsp_load_ema);
        metrics.set_buffer_info(frames as u32, sr);
        // 音切れ = 再生中のブロックが間に合わなかった回。先読みしないときは待ち切るので、周期を超えた回も数える
        // (停止中の処理時間スパイクは実際の音切れではないため除外する)。
        if self.local.missed || (load > 1.0 && self.local.any_playing()) {
            metrics.add_xrun();
        }

        // r.md #49: アイドル park の判定。atomic の読み書きだけなので RT 安全。
        //
        // 「無音」を条件に含めているので、リバーブの残響や自走プラグインが鳴っている間はカウンタが
        // 進まない = 音が途中で切れることは構造的に起きない。
        //
        // **描く処理の最後に置くこと** — publish を 0 に畳む処理が、上の meters / DSP load publish に
        // 上書きされてはならない。
        // r.md #156: デバイス入力を使っているトラック (モニター / 入力メーター) がある間は「走っている」扱いにする
        // (park するとコールバックが止まり、入力の音もメーターも止まる)。試聴も、素材の無音の間に止めない。
        let idle = engine::buffer_is_idle(
            self.shared.app_active.load(Ordering::Acquire),
            self.local.any_rolling() || self.local.any_input_live() || self.local.is_auditioning(),
            0,
            self.local.shared.export_running.load(Ordering::Acquire),
            peak_l,
            peak_r,
        );
        let idle_n =
            engine::advance_idle_counter(&self.shared.idle_silent_samples, idle, frames as u64);
        if idle_n >= self.idle_park_samples {
            if !self.shared.park_requested.swap(true, Ordering::AcqRel) {
                // park に入る前に「動くもの」を 0 で publish しておく (止まったメーターが点灯したまま
                // 凍結しないように)。mod scalars はパラメータ値なのでゼロにしない。
                for p in &self.local.projects {
                    p.clear_meters(self.bridge.project(p.telemetry_slot));
                }
                self.local.cancel_all();
                self.dsp_load_ema = 0.0;
                self.metrics.set_dsp_load_avg(0.0);
            }
        } else if self.shared.park_requested.load(Ordering::Acquire) {
            // 条件が崩れた (= resume 済み or 音が鳴り始めた)。要求を取り下げれば notify thread の
            // reconciler が stream を起こす。定常状態で書き込みを出さないよう load してから store。
            self.shared.park_requested.store(false, Ordering::Release);
        }
    }
}

/// デバイスが飢えた回を数える (描き方によらない物差し — `MetricsBridge::starve_count`)。
///
/// 1 回のフレーム数 = デバイスのバッファの空き、とみなす。開始直後の回はバッファが空なので全体の大きさが来る。
/// 以後それ以上が来た回 = デバイスが前の回までの音を出し切っていた (毎回同じ大きさで呼ぶ host では全部の回が
/// 当てはまるので、飢えの物差しにならない)。
pub(crate) struct StarveProbe {
    full: usize,
}

impl StarveProbe {
    pub(crate) fn new() -> Self {
        Self { full: 0 }
    }

    pub(crate) fn observe(&mut self, frames: usize, metrics: &MetricsBridgeHandle) {
        if self.full == 0 {
            self.full = frames;
        } else if frames >= self.full {
            metrics.add_starve();
        }
    }
}

#[cfg(test)]
mod tests;
