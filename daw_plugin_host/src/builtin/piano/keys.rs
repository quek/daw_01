//! 鍵ごとの弦とハンマーの値。
//!
//! 弦の長さ・張力・減衰とハンマーの質量・フェルトの硬さは、測定値の知られている鍵 (C2 / C4 / C7 は Chaigne &
//! Askenfelt 1994 と Bensa ほか 2003 の値に近づけてある) の間を、対数で補間する。両端は形を延ばした推定。

/// 鍵の範囲 (外の鍵は端の弦の値を使い、高さだけ延ばす)。
pub const LOWEST: u8 = 21;
pub const HIGHEST: u8 = 108;
/// この鍵から上はダンパーを持たない (離しても鳴り続ける)。
const FIRST_OPEN: u8 = 89;

/// 1 本の弦と、その弦の受け持ちぶんのハンマー。
#[derive(Clone, Copy, Debug)]
pub struct KeySpec {
    /// 弦の本数。
    pub strings: usize,
    /// 1 番目の倍音の高さ [Hz] (引き伸ばし調律込み)。
    pub hz: f32,
    /// 弦の硬さによる倍音のずれ: `f_n ∝ n √(1 + B n²)`。
    pub inharmonicity: f32,
    pub length: f32,
    pub tension: f32,
    /// 弦 1 本の質量 [kg]。
    pub mass: f32,
    /// 弦そのものの減衰 `σ_n = sigma0 + sigma1 (nπ/L)²` [1/s]。
    pub sigma0: f32,
    pub sigma1: f32,
    /// 打つ場所 (長さに対する割合)。
    pub strike: f32,
    pub hammer_mass: f32,
    /// フェルトのばね `F = K ξ^p`。
    pub felt_k: f32,
    pub felt_p: f32,
    /// ダンパーが足す減衰 [1/s]。
    pub damper: f32,
    /// 打鍵の衝撃 (鍵とアクションが底と枠を叩く) の大きさ。ハンマーの速さ 1 m/s あたり。
    pub knock: f32,
    /// 弾いた瞬間の雑音の大きさ。ハンマーの速さ 1 m/s あたり。
    pub noise: f32,
    /// 弦の力を、低音側・高音側の駒へ分ける倍率 (鍵ごとの音量の補正込み)。
    pub to: [f32; 2],
}

/// `(鍵, 値)` の列から、鍵 `x` を挟む 2 つの値と、その間の位置 (0..=1)。
fn around(points: &[(f32, f32)], x: f32) -> (f32, f32, f32) {
    let i = points.partition_point(|p| p.0 <= x).clamp(1, points.len() - 1);
    let ((x0, y0), (x1, y1)) = (points[i - 1], points[i]);
    (y0, y1, ((x - x0) / (x1 - x0)).clamp(0.0, 1.0))
}

/// 直線の補間。
fn lerp(points: &[(f32, f32)], x: f32) -> f32 {
    let (y0, y1, t) = around(points, x);
    y0 + (y1 - y0) * t
}

/// [`lerp`] の対数版 (値は正)。
fn log_lerp(points: &[(f32, f32)], x: f32) -> f32 {
    let (y0, y1, t) = around(points, x);
    y0 * (y1 / y0).powf(t)
}

fn inharmonicity(key: f32) -> f32 {
    log_lerp(&[(21.0, 3.0e-4), (40.0, 1.0e-4), (60.0, 3.8e-4), (72.0, 1.0e-3), (84.0, 2.8e-3), (96.0, 7.5e-3), (108.0, 1.8e-2)], key)
}

/// 引き伸ばし調律: 鍵 `key` の、平均律からのずれ [cent]。
///
/// 倍音が高い方へずれるので、オクターブは倍音どうしのうなりが消えるところまで広げて合わせる (下は 4 番目と 2 番目、
/// 上は 2 番目と 1 番目の倍音を合わせる)。A4 が 0。
fn stretch_cents(key: u8) -> f32 {
    let per_semitone = |k: f32| {
        let (b, up) = (inharmonicity(k), inharmonicity(k + 12.0));
        let wide = (1.0 + 16.0 * b) * (1.0 + up) / ((1.0 + b) * (1.0 + 4.0 * up));
        let narrow = (1.0 + 4.0 * b) / (1.0 + b);
        let ratio = if k < 60.0 { wide } else { narrow };
        600.0 * ratio.log2() / 12.0
    };
    let sum = |from: u8, to: u8| (from..to).map(|k| per_semitone(f32::from(k))).sum::<f32>();
    if key >= 69 { sum(69, key) } else { -sum(key, 69) }
}

/// MIDI の鍵 `key` の値。
pub fn spec(key: u8) -> KeySpec {
    let inside = key.clamp(LOWEST, HIGHEST);
    let k = f32::from(inside);
    let hz = 440.0 * ((f32::from(key) - 69.0) / 12.0 + stretch_cents(inside) / 1200.0).exp2();
    let length = log_lerp(&[(21.0, 2.0), (36.0, 1.6), (48.0, 1.15), (60.0, 0.62), (72.0, 0.34), (84.0, 0.18), (96.0, 0.095), (108.0, 0.052)], k);
    let tension = log_lerp(&[(21.0, 1700.0), (36.0, 1100.0), (48.0, 800.0), (60.0, 670.0), (84.0, 720.0), (108.0, 750.0)], k);
    KeySpec {
        strings: match inside {
            ..=29 => 1,
            30..=43 => 2,
            _ => 3,
        },
        hz,
        inharmonicity: inharmonicity(k),
        length,
        tension,
        mass: tension / (4.0 * length * hz * hz),
        sigma0: log_lerp(&[(21.0, 0.22), (36.0, 0.35), (48.0, 0.5), (60.0, 0.75), (72.0, 0.95), (84.0, 1.15), (96.0, 2.1), (108.0, 3.6)], k),
        sigma1: log_lerp(&[(21.0, 5.0e-5), (36.0, 7.5e-5), (60.0, 2.7e-4), (84.0, 6.0e-4), (108.0, 1.0e-3)], k),
        strike: lerp(&[(21.0, 0.118), (60.0, 0.12), (84.0, 0.1), (108.0, 0.065)], k),
        hammer_mass: log_lerp(&[(21.0, 1.0e-2), (36.0, 4.9e-3), (60.0, 2.97e-3), (84.0, 2.1e-3), (96.0, 1.5e-3), (108.0, 1.0e-3)], k),
        felt_k: log_lerp(&[(21.0, 2.0e8), (36.0, 4.0e8), (60.0, 4.5e9), (96.0, 2.0e12), (108.0, 9.0e12)], k),
        felt_p: lerp(&[(21.0, 2.2), (36.0, 2.3), (60.0, 2.5), (96.0, 3.0), (108.0, 3.1)], k),
        damper: if inside >= FIRST_OPEN { 0.0 } else { log_lerp(&[(21.0, 9.0), (48.0, 20.0), (72.0, 40.0), (88.0, 50.0)], k) },
        // 弦の音に対する割合が、録音した実物 (スタインウェイとヤマハ) と同じくらいになる値。
        knock: log_lerp(&[(21.0, 0.2), (60.0, 0.26), (72.0, 0.45), (84.0, 1.5), (96.0, 1.8), (102.0, 3.5), (108.0, 4.0)], k),
        noise: log_lerp(&[(21.0, 1.2), (60.0, 1.4), (72.0, 1.7), (84.0, 2.6), (96.0, 4.5), (108.0, 5.0)], k),
        to: to_bridges(k),
    }
}

/// 鍵盤の左端は低音側、右端は高音側の駒に近い。音量の補正は、同じ強さで弾いたときの聞こえを端から端までなだらかにする。
fn to_bridges(key: f32) -> [f32; 2] {
    let gain = common::dsp::db_to_amp(lerp(&[(21.0, 0.0), (72.0, 0.0), (84.0, 1.0), (96.0, 4.0), (108.0, 5.0)], key));
    let place = lerp(&[(21.0, 0.2), (108.0, 0.8)], key);
    [(1.0 - place).sqrt() * gain, place.sqrt() * gain]
}
