//! 8 レーンの f32 / 位相 (1 レーン = 1 ボイス)。
//!
//! x86_64 はビルドの要求水準 (`.cargo/config.toml` の x86-64-v3) にある AVX2 / FMA を直接呼ぶ。debug ビルド
//! (`opt-level = 1`) は自動ベクトル化をしないので、書いた形のまま速いことが要る。

pub const LANES: usize = 8;
/// メモリに置いた 8 レーン。
pub type Lane = [f32; LANES];
pub const ZERO: Lane = [0.0; LANES];

#[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
mod imp {
    use core::arch::x86_64::*;

    // SAFETY (この module の `unsafe` 全部): 使う命令は AVX2 / FMA だけで、この module はそれがビルドの
    // target feature にあるときだけコンパイルされる。ポインタを取るのは `loadu` / `storeu` だけで、どれも
    // 長さ 8 の配列の参照から渡す。

    #[derive(Clone, Copy)]
    pub struct F8(__m256);
    #[derive(Clone, Copy)]
    pub struct Phase8(__m256i);

    impl F8 {
        #[inline(always)]
        pub fn splat(v: f32) -> Self {
            Self(unsafe { _mm256_set1_ps(v) })
        }
        #[inline(always)]
        pub fn load(v: &[f32; 8]) -> Self {
            Self(unsafe { _mm256_loadu_ps(v.as_ptr()) })
        }
        #[inline(always)]
        pub fn store(self, out: &mut [f32; 8]) {
            unsafe { _mm256_storeu_ps(out.as_mut_ptr(), self.0) }
        }
        #[inline(always)]
        pub fn add(self, o: Self) -> Self {
            Self(unsafe { _mm256_add_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn sub(self, o: Self) -> Self {
            Self(unsafe { _mm256_sub_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn mul(self, o: Self) -> Self {
            Self(unsafe { _mm256_mul_ps(self.0, o.0) })
        }
        /// `self * m + a`
        #[inline(always)]
        pub fn mul_add(self, m: Self, a: Self) -> Self {
            Self(unsafe { _mm256_fmadd_ps(self.0, m.0, a.0) })
        }
        #[inline(always)]
        pub fn div(self, o: Self) -> Self {
            Self(unsafe { _mm256_div_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn max(self, o: Self) -> Self {
            Self(unsafe { _mm256_max_ps(self.0, o.0) })
        }
        /// 2 のべき (`n` は整数、-126..=127)。
        #[inline(always)]
        pub fn exp2_int(n: Self) -> Self {
            Self(unsafe {
                let e = _mm256_add_epi32(_mm256_cvtps_epi32(n.0), _mm256_set1_epi32(127));
                _mm256_castsi256_ps(_mm256_slli_epi32::<23>(e))
            })
        }
        #[inline(always)]
        pub fn min(self, o: Self) -> Self {
            Self(unsafe { _mm256_min_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn abs(self) -> Self {
            Self(unsafe { _mm256_andnot_ps(_mm256_set1_ps(-0.0), self.0) })
        }
        /// `sign` の符号ビットを掛ける。
        #[inline(always)]
        pub fn xor_sign(self, sign: Self) -> Self {
            Self(unsafe { _mm256_xor_ps(self.0, _mm256_and_ps(_mm256_set1_ps(-0.0), sign.0)) })
        }
        /// 最も近い整数へ。
        #[inline(always)]
        pub fn round(self) -> Self {
            Self(unsafe { _mm256_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(self.0) })
        }
        /// レーンごとに `self >= o` (bit i = レーン i)。
        #[inline(always)]
        pub fn ge_mask(self, o: Self) -> u32 {
            unsafe { _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_GE_OQ>(self.0, o.0)) as u32 }
        }
        /// `|test| < eps` のレーンを `then` にする。
        #[inline(always)]
        pub fn replace_where_small(self, test: Self, eps: f32, then: Self) -> Self {
            let small = unsafe { _mm256_cmp_ps::<_CMP_LT_OQ>(test.abs().0, _mm256_set1_ps(eps)) };
            Self(unsafe { _mm256_blendv_ps(self.0, then.0, small) })
        }
        /// レーン 0 / 1 だけに値を入れる。
        #[inline(always)]
        pub fn pair(a: f32, b: f32) -> Self {
            Self(unsafe { _mm256_setr_ps(a, b, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0) })
        }
        /// レーン 0 = `a` の全レーンの和、1 = `b` の和 (2 / 3 も同じ、残りは 0)。
        #[inline(always)]
        pub fn pair_of_sums(a: Self, b: Self) -> Self {
            unsafe {
                let h = _mm256_hadd_ps(a.0, b.0);
                let q = _mm_add_ps(_mm256_castps256_ps128(h), _mm256_extractf128_ps::<1>(h));
                Self(_mm256_zextps128_ps256(_mm_hadd_ps(q, q)))
            }
        }
        /// レーン 0 + レーン 1。
        #[inline(always)]
        pub fn sum_of_pair(self) -> f32 {
            unsafe {
                let d = _mm256_castps256_ps128(self.0);
                _mm_cvtss_f32(_mm_add_ss(d, _mm_shuffle_ps::<1>(d, d)))
            }
        }
        #[inline(always)]
        pub fn sum(self) -> f32 {
            unsafe {
                let q = _mm_add_ps(_mm256_castps256_ps128(self.0), _mm256_extractf128_ps::<1>(self.0));
                let d = _mm_add_ps(q, _mm_movehl_ps(q, q));
                _mm_cvtss_f32(_mm_add_ss(d, _mm_shuffle_ps::<1>(d, d)))
            }
        }
    }

    impl Phase8 {
        #[inline(always)]
        pub fn load(v: &[u32; 8]) -> Self {
            Self(unsafe { _mm256_loadu_si256(v.as_ptr().cast()) })
        }
        #[inline(always)]
        pub fn store(self, out: &mut [u32; 8]) {
            unsafe { _mm256_storeu_si256(out.as_mut_ptr().cast(), self.0) }
        }
        #[inline(always)]
        pub fn advance(self, inc: Self) -> Self {
            Self(unsafe { _mm256_add_epi32(self.0, inc.0) })
        }
        /// 周期を 1 とした位相 `-0.5..0.5`。
        #[inline(always)]
        pub fn turns(self) -> F8 {
            F8(unsafe { _mm256_mul_ps(_mm256_cvtepi32_ps(self.0), _mm256_set1_ps(1.0 / 4_294_967_296.0)) })
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma")))]
compile_error!("内蔵音源は x86-64-v3 (AVX2 / FMA) が要る。`.cargo/config.toml` の rustflags が効いているか確かめる");

pub use imp::{F8, Phase8};

/// `sin(2πx) * gain` (`x` = 周期を 1 とした位相、範囲は任意)。1/4 周期へ折り返して 7 次の奇多項式 (minimax) で
/// 求める。sin の誤差は 6e-7 (-124 dB) 以下。
///
/// 掛け算の順は、`x` から結果までの依存を短くする形 (フィードバックは 1 サンプルずつしか進めず、この長さで速さが
/// 決まる)。
#[inline(always)]
pub fn sin_turns(x: F8, gain: F8) -> F8 {
    let x = x.sub(x.round());
    let quarter = F8::splat(0.25);
    let t = quarter.sub(x.abs().sub(quarter).abs());
    let t2 = t.mul(t);
    let high = t2.mul_add(F8::splat(-70.993_47), F8::splat(81.340_77));
    let low = t2.mul_add(F8::splat(-41.337_143), F8::splat(6.283_164));
    high.mul_add(t2.mul(t2), low).mul(t.mul(gain).xor_sign(x))
}

/// 平滑化の 1 刻み: `from` から `target` までの残りの `smooth` 割を詰め、差が `1e-6` を切ったら目標に着かせる
/// (0 へ近づき続けると非正規化数になる)。
#[inline(always)]
pub fn approach(from: F8, target: F8, smooth: F8) -> F8 {
    let diff = target.sub(from);
    diff.mul_add(smooth, from).replace_where_small(diff, 1e-6, target)
}

/// 減衰しきった値を 0 にする (非正規化数は 1 演算が桁違いに遅い)。
#[inline(always)]
pub fn drop_dust(v: &mut Lane) {
    let x = F8::load(v);
    x.replace_where_small(x, 1e-20, F8::splat(0.0)).store(v);
}

/// `2^x` (`x` は -126..=126)。誤差は相対 4e-6 以下 (高さにして 0.01 cent 未満)。
#[inline(always)]
pub fn exp2(x: F8) -> F8 {
    let n = x.round();
    let f = x.sub(n);
    // e^(f ln 2) のテイラー展開 (|f| <= 0.5)。
    let p = F8::splat(0.001_333_355_8);
    let p = p.mul_add(f, F8::splat(0.009_618_129));
    let p = p.mul_add(f, F8::splat(0.055_504_11));
    let p = p.mul_add(f, F8::splat(0.240_226_5));
    let p = p.mul_add(f, F8::splat(std::f32::consts::LN_2));
    p.mul_add(f, F8::splat(1.0)).mul(F8::exp2_int(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp2_matches_the_real_power() {
        for i in -2000..2000 {
            let x = i as f32 / 97.0;
            let mut out = [0.0; LANES];
            exp2(F8::splat(x)).store(&mut out);
            assert!((out[5] / x.exp2() - 1.0).abs() < 4e-6, "x={x} got={} want={}", out[5], x.exp2());
        }
    }

    #[test]
    fn sin_turns_matches_the_real_sine_over_many_periods() {
        for i in -4000..4000i32 {
            let x = f64::from(i) / 997.0;
            let mut out = [0.0; LANES];
            sin_turns(F8::splat(x as f32), F8::splat(1.0)).store(&mut out);
            let want = (std::f64::consts::TAU * f64::from(x as f32)).sin();
            assert!((f64::from(out[3]) - want).abs() < 2e-6, "x={x} got={} want={want}", out[3]);
        }
    }
}
