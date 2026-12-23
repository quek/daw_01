//! Per-source envelope follower (docs/plan_modulation.md §3).
//!
//! RT-safe: no alloc / lock / IO. One [`FollowerSlot`] per `ModSource`,
//! owned by the [`super::Schedule`] (rebuilt on recompile, persists across
//! buffers). `compile_schedule` bakes the coefficients from `FollowerConfig`
//! once; the audio thread only runs the per-sample one-pole math each buffer.

use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use common::dsp::finite_or_zero;
use common::model::{BandFilter, FollowerConfig, FollowerMode};

/// 刻み境界の envelope を保持する本数 (2 の冪、剰余を安く取るため)。
/// **1 buffer で踏む刻み数 + 遅れ**より大きいこと。
const FOLLOWER_HIST: usize = 64;

/// **変調がフォロワーの値を読むときの遅れ (刻み数)。**
///
/// フォロワーの env は「その buffer の音」を通してからでないと出ない。一方
/// 変調の値面は**描く前に**作る必要がある (描画がそれを消費する) ので、
/// 同じ buffer の env は原理的に使えない。そこで **buffer 長に依存しない
/// 固定の刻み数**だけ遡って読む。
///
/// 1 buffer で踏む刻み数 (最大 [`crate::mod_tick::MAX_TICKS_PER_BUFFER`]) 以上に
/// しておけば、要求する刻みは必ず**前の buffer で記録済み**になる。これで
/// live (device buffer 長は可変) と書き出し (1024 固定) の遅れ量が一致する —
/// 以前は「1 buffer 前」だったので 480 frame なら 10ms、1024 frame なら 21.3ms と
/// 環境で変わり、サイドチェインの立ち上がりが聴いた音と書き出しでずれていた。
pub const FOLLOWER_LAG_TICKS: i64 = crate::mod_tick::MAX_TICKS_PER_BUFFER as i64;

/// One-pole smoothing coefficient for a cutoff `fc` Hz at `sample_rate`
/// (`y += a*(x - y)`).
fn one_pole_coeff(fc_hz: f32, sample_rate: u32) -> f32 {
    common::dsp::one_pole_coeff(fc_hz, sample_rate as f32)
}

/// Attack/release one-pole coefficient (`y += a*(x - y)`) for a time constant in
/// milliseconds. `ms <= 0` yields an instantaneous (coefficient `1.0`) response.
fn time_coeff(ms: f32, sample_rate: u32) -> f32 {
    1.0 - common::dsp::smoothing_coeff(ms, sample_rate as f32)
}

/// One-pole band filter (high-pass then low-pass = band-pass) used to
/// isolate e.g. a kick's frequency band before envelope detection. State is
/// scalar (the detector signal is mono), so this is a couple of FLOPs/sample.
#[derive(Debug, Clone, Copy)]
struct Band {
    a_hp: f32,
    a_lp: f32,
    /// State: the low-pass whose output is subtracted to form the high-pass.
    lp_hp: f32,
    /// State: the final low-pass.
    lp: f32,
}

impl Band {
    fn new(f: &BandFilter, sample_rate: u32) -> Self {
        Self {
            a_hp: one_pole_coeff(f.hp_hz, sample_rate),
            a_lp: one_pole_coeff(f.lp_hz, sample_rate),
            lp_hp: 0.0,
            lp: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        // high-pass = x - low-pass(x) at the hp cutoff.
        self.lp_hp += self.a_hp * (x - self.lp_hp);
        let hp = x - self.lp_hp;
        // low-pass at the lp cutoff.
        self.lp += self.a_lp * (hp - self.lp);
        self.lp
    }
}

/// Per-`ModSource` envelope follower. Coefficients are baked at compile time
/// (`from_config`); the audio thread advances [`Self::env`] each buffer via
/// [`Self::process_block`]. `env` は block-rate で変調値面
/// ([`common::mod_plane::ModPlane`]) に載って GUI へ publish され、param 変調では
/// 制御刻みごとにサンプルされる。**値面のアドレスは `ModSource::id`**
/// (SSoT は `common/src/mod_plane.rs` の module doc)。
#[derive(Debug, Clone, Copy)]
pub struct FollowerSlot {
    atk: f32,
    rel: f32,
    gain: f32,
    mode: FollowerMode,
    rectify: bool,
    band: Option<Band>,
    /// Running smoothed envelope (`>= 0`). Persists across buffers; reset to
    /// `0` only when the schedule is recompiled.
    pub env: f32,
}

/// 刻み境界ごとの envelope の記録。変調はここを [`FOLLOWER_LAG_TICKS`] だけ遡って読む。
///
/// 書くのは follower を進める手、読むのは次のブロックを計画する側 — 計画する側は、読む刻みを書くブロックが終わって
/// いれば、その後のブロックがまだ書いている間でも読む (`engine::pipeline`)。だから走行状態と分けて atomic で持つ。
#[derive(Debug)]
pub struct FollowerHist {
    /// 絶対刻み番号 % [`FOLLOWER_HIST`] で引く (f32 の bit)。
    env: [AtomicU32; FOLLOWER_HIST],
    /// 書いた最新の絶対刻み番号 (`i64::MIN` = まだ 1 つも無い)。
    tick: AtomicI64,
}

impl Default for FollowerHist {
    fn default() -> Self {
        Self { env: std::array::from_fn(|_| AtomicU32::new(0)), tick: AtomicI64::new(i64::MIN) }
    }
}

impl FollowerHist {
    fn record(&self, tick: i64, env: f32) {
        self.env[(tick as usize) % FOLLOWER_HIST].store(env.to_bits(), Ordering::Relaxed);
        self.tick.store(tick, Ordering::Relaxed);
    }

    /// 非有限の記録を 0 にする。
    fn scrub(&self) {
        for v in self.env.iter().filter(|v| !f32::from_bits(v.load(Ordering::Relaxed)).is_finite()) {
            v.store(0, Ordering::Relaxed);
        }
    }

    /// 再 compile を跨いで記録を引き継ぐ (RT 安全: 写すだけ)。
    pub fn copy_from(&self, old: &Self) {
        for (d, s) in self.env.iter().zip(&old.env) {
            d.store(s.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        self.tick.store(old.tick.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    /// 絶対刻み `tick` 時点の envelope。
    ///
    /// 記録の窓 (直近 [`FOLLOWER_HIST`] 刻み) の外なら、記録した中でいちばん近い刻みの値。**走行中の envelope へは
    /// 倒さない** — 「今どこまで音を通したか」= buffer の切り方が滲み出て、live と書き出しが食い違う。
    #[must_use]
    #[inline]
    pub fn env_at_tick(&self, tick: i64) -> f32 {
        let newest = self.tick.load(Ordering::Relaxed);
        if tick < 0 || newest == i64::MIN {
            // 曲頭より前 / まだ 1 つも記録が無い = 無音。
            return 0.0;
        }
        #[allow(clippy::cast_possible_wrap)]
        let cap = FOLLOWER_HIST as i64;
        let t = tick.clamp((newest - cap + 1).max(0), newest);
        f32::from_bits(self.env[(t as usize) % FOLLOWER_HIST].load(Ordering::Relaxed))
    }
}

impl FollowerSlot {
    pub fn from_config(cfg: &FollowerConfig, sample_rate: u32) -> Self {
        Self {
            atk: time_coeff(cfg.attack_ms, sample_rate),
            rel: time_coeff(cfg.release_ms, sample_rate),
            gain: cfg.gain,
            mode: cfg.mode,
            rectify: cfg.rectify,
            band: cfg.band_filter.as_ref().map(|f| Band::new(f, sample_rate)),
            env: 0.0,
        }
    }

    /// r.md #89: **変調された係数を刻みごとに差し込む。**
    ///
    /// `from_config` が compile 時に焼いた係数だけを読む作りだと、フォロワーの
    /// A / R / ゲイン / 帯域を変調先にしても何も起きない (器だけあって効かない)。
    /// 走行状態 (`env` と帯域フィルタの内部状態) は触らないので、刻みごとに
    /// 呼んでも滑らかに繋がる。
    ///
    /// 帯域フィルタは **compile 時に有効だったときだけ**係数を差し替える —
    /// 変調で `Some`/`None` が切り替わると走行状態が飛ぶうえ、`BandFilter` の
    /// 有無は config の構造 (topology) であって連続量ではない。
    ///
    /// RT-safe: 係数の算術のみ (確保・ロック無し)。
    pub fn set_effective(&mut self, e: crate::mod_tick::FollowerEff, sample_rate: u32) {
        self.atk = time_coeff(e.attack_ms, sample_rate);
        self.rel = time_coeff(e.release_ms, sample_rate);
        self.gain = e.gain;
        if let Some(b) = self.band.as_mut() {
            b.a_hp = one_pole_coeff(e.hp_hz, sample_rate);
            b.a_lp = one_pole_coeff(e.lp_hz, sample_rate);
        }
    }

    /// Schedule 再 compile 間の状態移送 (`Schedule::adopt_state_from`)。
    /// 係数 (attack/release/gain/band cutoff — 新 config 由来) は保持した
    /// まま、走行状態 (`env` + band filter state) だけを `old` から引き継ぐ。
    /// これで topology 編集ごとに follower env が 0 へ落ちて変調先が段差を
    /// 踏む問題が消える。RT-safe: f32 コピーのみ。
    pub fn adopt_state_from(&mut self, old: &FollowerSlot) {
        self.env = old.env;
        if let (Some(nb), Some(ob)) = (self.band.as_mut(), old.band.as_ref()) {
            nb.lp_hp = ob.lp_hp;
            nb.lp = ob.lp;
        }
    }

    /// Advance the envelope over `n` frames of the source track's stereo
    /// scratch. Order matches docs/plan_modulation.md §3: stereo detector →
    /// optional band filter → pre-gain → rectify → attack/release one-pole.
    /// RT-safe: pure arithmetic over the provided slices, no alloc / lock.
    /// `first_sample` は `l[0]` の **絶対 song サンプル位置** — 刻み境界を跨ぐたびに
    /// その時点の envelope を `hist` へ記録するために要る (境界は絶対位置で
    /// 決まるので、buffer の切り方に依存しない)。
    ///
    /// 非有限の検出値は 0 とみなし、状態 (envelope / 帯域フィルタ) が非有限なら block 末に
    /// 無音へ戻す (`docs/plan_rack_native_devices.md` §12.2 の検出器の規則) — 状態は再 compile を
    /// 跨いで引き継がれるので、1 サンプルの inf が曲を開き直すまで変調を NaN に固着させる。
    #[inline]
    pub fn process_block(&mut self, hist: &FollowerHist, l: &[f32], r: &[f32], n: usize, first_sample: u64) {
        let n = n.min(l.len()).min(r.len());
        let tick_frames = u64::from(crate::mod_tick::MOD_TICK_FRAMES);
        let mut env = self.env;
        for i in 0..n {
            let det = match self.mode {
                FollowerMode::Peak => l[i].abs().max(r[i].abs()),
                FollowerMode::Rms => (0.5 * (l[i] * l[i] + r[i] * r[i])).sqrt(),
            };
            let det = finite_or_zero(det);
            let det = match &mut self.band {
                Some(b) => b.process(det),
                None => det,
            };
            let det = finite_or_zero(det * self.gain);
            let t = if self.rectify { det.abs() } else { det };
            let coeff = if t > env { self.atk } else { self.rel };
            env += coeff * (t - env);
            // サンプル `abs` を通した直後が刻み境界 `abs+1` なら、その境界の値を記録。
            let boundary = first_sample + i as u64 + 1;
            if boundary.is_multiple_of(tick_frames) {
                #[allow(clippy::cast_possible_wrap)]
                let tick = (boundary / tick_frames) as i64;
                hist.record(tick, env);
            }
        }
        self.env = env;
        if !env.is_finite() {
            self.env = 0.0;
            hist.scrub();
        }
        if let Some(b) = self.band.as_mut()
            && !(b.lp_hp.is_finite() && b.lp.is_finite())
        {
            b.lp_hp = 0.0;
            b.lp = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: usize = crate::mod_tick::MOD_TICK_FRAMES as usize;

    fn cfg() -> FollowerConfig {
        FollowerConfig { attack_ms: 1.0, release_ms: 50.0, ..FollowerConfig::default() }
    }

    /// **フォロワーの遅れが buffer の切り方に依存しない**こと (r.md #89)。
    ///
    /// 変調の値面は音を描く**前**に作るので、同じ buffer の env は原理的に使えない。
    /// 遡る量を「1 buffer」で決めていた頃は live (480 frame = 10ms) と書き出し
    /// (1024 frame = 21.3ms) でサイドチェインの立ち上がりがずれていた。
    ///
    /// ここでは実際の消費順を再現する — buffer ごとに **先に**その buffer の刻みが
    /// 読む env を集め、**後で**その buffer の音を通す。集めた列を絶対刻み番号で
    /// 突き合わせるので、切り方を変えても一致しなければ落ちる。
    #[test]
    fn 変調が読むenvはbufferの切り方に依存しない() {
        let sr = 48_000;
        let n = 40 * TICK;
        // 立ち上がりの位置がはっきり出る断続入力 (キック相当)。
        let sig: Vec<f32> = (0..n).map(|i| if i % 800 < 100 { 0.9 } else { 0.0 }).collect();
        let run = |chunks: &[usize]| {
            let mut fs = FollowerSlot::from_config(&cfg(), sr);
            let hist = FollowerHist::default();
            let mut seen: Vec<(i64, f32)> = Vec::new();
            let mut at = 0usize;
            for &c in chunks {
                let end = (at + c).min(n);
                if at >= end {
                    continue;
                }
                // 1) この buffer が踏む刻みが読む env (= 音を通す前)。
                let first_tick = (at / TICK) as i64;
                let last_tick = ((end - 1) / TICK) as i64;
                for k in first_tick..=last_tick {
                    seen.push((k, hist.env_at_tick(k - FOLLOWER_LAG_TICKS)));
                }
                // 2) そのあとで音を通す。
                fs.process_block(&hist, &sig[at..end], &sig[at..end], end - at, at as u64);
                at = end;
            }
            seen
        };
        let a = run(&[1024, 1024, 512]);
        let b = run(&[480, 544, 512, 1024, 2]);
        // 刻み番号で突き合わせる (切り方が違うと踏む刻みの重複の仕方が変わる)。
        for (k, va) in &a {
            if let Some((_, vb)) = b.iter().find(|(kk, _)| kk == k) {
                assert_eq!(va, vb, "tick={k} の env が buffer の切り方で変わった");
            }
        }
        assert!(a.iter().any(|(_, v)| *v > 0.01), "そもそも env が動いている");
    }

    /// 検出する音に非有限のサンプル (±inf / NaN) が 1 サンプル混ざっても、envelope と帯域フィルタの
    /// 状態は固着しない (§12.2 の検出器の規則)。以後の envelope は有限で、無音なら 0 へ戻り、
    /// 音が来ればまた追従する。状態は再 compile を跨いで引き継がれるので、固着すると曲を開き直すまで直らない。
    #[test]
    fn 非有限のサンプルでenvelopeが固着しない() {
        let sr = 48_000;
        let block = 4 * TICK;
        let band = Some(BandFilter { hp_hz: 40.0, lp_hz: 200.0 });
        for band_filter in [None, band] {
            for poison in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
                let c = FollowerConfig { attack_ms: 1.0, release_ms: 10.0, band_filter, ..FollowerConfig::default() };
                let mut fs = FollowerSlot::from_config(&c, sr);
                let hist = FollowerHist::default();
                let mut at = 0u64;
                let run = |fs: &mut FollowerSlot, at: &mut u64, sig: &[f32]| {
                    fs.process_block(&hist, sig, sig, sig.len(), *at);
                    *at += sig.len() as u64;
                };
                let mut hit = vec![0.5f32; block];
                hit[7] = poison;
                run(&mut fs, &mut at, &hit);
                for _ in 0..200 {
                    run(&mut fs, &mut at, &vec![0.0; block]);
                }
                let label = format!("band={} poison={poison}", band_filter.is_some());
                let tick = (at / TICK as u64) as i64 - 1;
                assert!(fs.env.is_finite() && fs.env.abs() < 1e-3, "{label}: 無音で 0 へ戻る ({})", fs.env);
                assert!(hist.env_at_tick(tick).is_finite(), "{label}");
                let tone: Vec<f32> = (0..block).map(|i| 0.8 * (i as f32 * 0.0125).sin()).collect();
                for _ in 0..20 {
                    run(&mut fs, &mut at, &tone);
                }
                assert!(fs.env.is_finite() && fs.env > 0.01, "{label}: また追従する ({})", fs.env);
            }
        }
    }
}
