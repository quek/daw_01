//! デバイスのフレームの通し番号と、時刻 ([`common::mono_time`]) の対応。
//!
//! コールバックの起きる時刻は揺れる (遅れることはあっても、早まることはほぼ無い) ので、直近の数秒で一番早かった回を「遅れずに
//! 起きた回」とみなす。フレームの進む速さは公称のサンプルレートで、水晶のずれ (数十 ppm) は数秒の窓が追う。
//!
//! フレームはコールバックが来ない間 (アイドルの park・開き直し・音切れ) は進まないが、時刻は進む。対応が跳んだら、その回から当て直して
//! [`DeviceClock::epoch`] を進める。

/// 一番早かった回を探す窓の、半分の長さ。
const WINDOW_NS: f64 = 2e9;
/// これより大きく遅れた回は、間が空いたとみなしてすぐ当て直す (周期の数で、下限つき)。
const GAP_PERIODS: f64 = 3.0;
const GAP_MIN_NS: f64 = 50e6;
/// これだけの遅れがこの長さ続いたら、揺れではなく対応がずれた。
const SHIFT_NS: f64 = 2e6;
const SHIFT_HOLD_NS: f64 = 500e6;

/// 今のところの対応。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DeviceClock {
    /// フレーム 0 に当たる時刻 (ns)。フレームの速さは公称 ([`ns_per_frame`])。
    pub zero_ns: f64,
    /// 当て直した回数。違う epoch の 2 点の間では、フレームの差から時間の差を出せない。
    pub epoch: u32,
}

#[must_use]
pub fn ns_per_frame(sample_rate: u32) -> f64 {
    1e9 / f64::from(sample_rate.max(1))
}

/// コールバックの入口の時刻から [`DeviceClock`] を当てる。
#[derive(Debug)]
pub struct ClockFit {
    ns_per_frame: f64,
    clock: DeviceClock,
    /// 今の窓と 1 つ前の窓の、フレーム 0 の時刻の最小。
    window: [f64; 2],
    window_since: f64,
    /// 遅れ続けている間の、始まりの時刻と最小。
    late: Option<(f64, f64)>,
    last_frame: Option<u64>,
}

impl ClockFit {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        Self {
            ns_per_frame: ns_per_frame(sample_rate),
            clock: DeviceClock::default(),
            window: [f64::INFINITY; 2],
            window_since: 0.0,
            late: None,
            last_frame: None,
        }
    }

    /// 時刻 `now_ns` に、先頭が `frame` の `frames` フレームの回が来た。RT 安全。
    #[allow(clippy::cast_precision_loss)]
    pub fn observe(&mut self, now_ns: u64, frame: u64, frames: usize) -> DeviceClock {
        let now = now_ns as f64;
        let zero = now - frame as f64 * self.ns_per_frame;
        let gap = (GAP_PERIODS * frames as f64 * self.ns_per_frame).max(GAP_MIN_NS);
        let behind = zero - self.clock.zero_ns;
        if self.last_frame.replace(frame).is_none_or(|last| frame < last) || behind > gap {
            self.refit(now, zero);
            return self.clock;
        }
        self.late = (behind > SHIFT_NS).then(|| self.late.map_or((now, zero), |(since, min)| (since, min.min(zero))));
        if let Some((since, min)) = self.late.filter(|(since, _)| now - since >= SHIFT_HOLD_NS) {
            self.refit(since, min);
            return self.clock;
        }
        if now - self.window_since > WINDOW_NS {
            self.window = [f64::INFINITY, self.window[0]];
            self.window_since = now;
        }
        self.window[0] = self.window[0].min(zero);
        self.clock.zero_ns = self.window[0].min(self.window[1]);
        self.clock
    }

    fn refit(&mut self, now: f64, zero: f64) {
        self.clock = DeviceClock { zero_ns: zero, epoch: self.clock.epoch.wrapping_add(1) };
        self.window = [zero, f64::INFINITY];
        self.window_since = now;
        self.late = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;
    const N: usize = 256;

    /// `turns` 回の回を、`at(回)` だけ遅れて起こした対応の列。
    fn fit(turns: u64, late_ns: impl Fn(u64) -> f64) -> Vec<DeviceClock> {
        let mut fit = ClockFit::new(SR);
        (0..turns)
            .map(|k| {
                let frame = k * N as u64;
                let now = 1e12 + frame as f64 * ns_per_frame(SR) + late_ns(k);
                fit.observe(now as u64, frame, N)
            })
            .collect()
    }

    /// コールバックの起きる時刻が数 ms 揺れても、対応は 0.1 ms も動かない。
    #[test]
    fn 起きる時刻の揺れは対応に乗らない() {
        let jitter = |k: u64| f64::from(common::modulators::random_unit(7, k as i64)) * 4e6;
        let clocks = fit(4_000, jitter);
        for c in &clocks[200..] {
            assert_eq!(c.epoch, clocks[0].epoch);
            assert!((c.zero_ns - 1e12).abs() < 1e5, "{}", c.zero_ns - 1e12);
        }
    }

    /// 間が空いたら、その回から当て直す。小さいずれも、続けば当て直す。
    #[test]
    fn 間が空いたら当て直す() {
        let clocks = fit(1_000, |k| if k < 500 { 0.0 } else { 3e9 });
        assert_eq!(clocks[499].epoch + 1, clocks[500].epoch);
        assert!((clocks[500].zero_ns - 1e12 - 3e9).abs() < 1e3);
        assert_eq!(clocks[999].epoch, clocks[500].epoch);

        let clocks = fit(1_000, |k| if k < 500 { 0.0 } else { 5e6 });
        assert_eq!(clocks[999].epoch, clocks[499].epoch + 1);
        assert!((clocks[999].zero_ns - 1e12 - 5e6).abs() < 1e3);
    }

    /// 水晶のずれには、数秒の窓で付いていく。
    #[test]
    fn 水晶のずれに付いていく() {
        let clocks = fit(20_000, |k| k as f64 * N as f64 * ns_per_frame(SR) * 50e-6);
        let last = 19_999.0 * N as f64 * ns_per_frame(SR) * 50e-6;
        assert!((clocks[19_999].zero_ns - 1e12 - last).abs() < 3e5, "{}", clocks[19_999].zero_ns - 1e12 - last);
    }
}
