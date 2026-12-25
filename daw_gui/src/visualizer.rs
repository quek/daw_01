//! 音の可視化 (`docs/plan_daw_screen_mv.md` P4): ソノグラム / 流れる波形 / スペクトラム / オシロを CPU で
//! BGRA の絵に描く。可視化 device (`common::video_fx::VisualizerKind`) を置いたトラックの合成画に、下 1/4 の帯
//! ([`VIS_DEST`]) として入る (Transform で動かす)。
//!
//! 抽象図形 (`docs/plan_vis_figures.md`、`VisualizerKind::is_figure`) は画面全体に GPU で描く: CPU は音の特徴
//! ([`analysis`]) から描くもの ([`figure`]) を組むだけで、描画 ([`gpu`]) は合成のとき (`group_compose`)。
//!
//! 音は「いまの時刻で終わる mono の列」で受ける。live は `device_scope_bridge` の slot から ([`VisLive`])、
//! 書き出しは `common::vis_sidecar` から (`export_layers::VideoLayers`)。描くのは同じ [`VisRenderer`] なので
//! live と書き出しで同じ絵になる。ソノグラムの列は絶対サンプル位置で区切ってキャッシュする (毎フレーム
//! 増えた列だけ FFT する)。

pub mod analysis;
pub mod figure;
pub mod gpu;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use common::video_fx::{VideoFxDef, VisualizerKind, vis_param};
use figure::{FigureFrame, FigureStyle};
use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

/// 可視化の絵を置く場所 (トラックの合成画の中の正規化座標 `(x, y, w, h)`): 下 1/4 の帯。
pub const VIS_DEST: (f32, f32, f32, f32) = (0.0, 0.75, 1.0, 0.25);

/// 流れる種類の時間幅の上限 (秒、param の max) と、FFT の窓の最大。履歴はこれだけ持てば足りる。
const MAX_SPAN_SECS: f32 = 30.0;
const MAX_FFT: usize = 4096;
/// dB の下限 (これ以下は透明)。
const FLOOR_DB: f32 = -80.0;

/// 解決済みの 1 つの可視化 (param はこのフレームの実値)。
#[derive(Debug, Clone, PartialEq)]
pub struct VisualizerFrame {
    pub device_id: u64,
    pub kind: VisualizerKind,
    pub style: VisLook,
}

/// 種類ごとの見た目の param。
#[derive(Debug, Clone, PartialEq)]
pub enum VisLook {
    Meter(VisStyle),
    Figure(Box<FigureStyle>),
}

impl VisLook {
    #[must_use]
    pub fn from_params(kind: VisualizerKind, def: &VideoFxDef, params: &[f32]) -> Self {
        if kind.is_figure() {
            Self::Figure(Box::new(FigureStyle::from_params(def, params)))
        } else {
            Self::Meter(VisStyle::from_params(def, params))
        }
    }

    /// 描くのに遡る音の長さ (秒、FFT の窓を除く)。
    fn span_secs(&self) -> f32 {
        match self {
            Self::Meter(st) => st.span_secs,
            Self::Figure(_) => analysis::READ_SECS,
        }
    }
}

/// `inst` の絵が遡る音の長さ (秒)。カーブで動く場合は lane の既定値で見積もる。
pub(crate) fn lookback_secs(
    inst: &common::model::PluginInstance,
    kind: VisualizerKind,
    lanes: &[common::model::AutomationLane],
) -> f64 {
    let Some(def) = common::video_fx::def_by_id(&inst.plugin_id) else { return 0.0 };
    let params: Vec<f32> =
        def.params.iter().map(|p| p.kind.norm_to_real(common::video_fx::param_base(inst, p, lanes))).collect();
    // FFT の窓のぶんを足す。
    f64::from(VisLook::from_params(kind, def, &params).span_secs()) + 0.5
}

/// 描いた (計器) / 描くものを組んだ (抽象図形) 1 フレーム。`Arc` が同じなら絵も同じ。
#[derive(Debug, Clone)]
pub enum VisPicture {
    Image(Arc<VisImage>),
    Figure(Arc<FigureFrame>),
}

/// 見た目の param (実値)。種類に無い param は既定値。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisStyle {
    pub rgb: [f32; 3],
    pub span_secs: f32,
    pub freq_min: f32,
    pub freq_max: f32,
    pub bg_opacity: f32,
    pub gain: f32,
}

impl VisStyle {
    /// `def` の並びの実値 `params` から読む。
    #[must_use]
    pub fn from_params(def: &VideoFxDef, params: &[f32]) -> Self {
        let get = |key: &str, default: f32| def.param_index(key).and_then(|i| params.get(i)).copied().unwrap_or(default);
        let hue = get(vis_param::HUE, 190.0);
        let sat = get(vis_param::SATURATION, 0.7);
        let val = get(vis_param::BRIGHTNESS, 1.0);
        let fmin = get(vis_param::FREQ_MIN, 40.0);
        let fmax = get(vis_param::FREQ_MAX, 14_000.0).max(fmin * 1.01);
        Self {
            rgb: hsv_to_rgb(hue, sat, val),
            span_secs: get(vis_param::SPAN, 6.0).clamp(0.001, MAX_SPAN_SECS),
            freq_min: fmin,
            freq_max: fmax,
            bg_opacity: get(vis_param::BG_OPACITY, 0.0).clamp(0.0, 1.0),
            gain: 10f32.powf(get(vis_param::GAIN_DB, 0.0) / 20.0),
        }
    }
}

fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> [f32; 3] {
    let h = (h_deg.rem_euclid(360.0)) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

/// 描いた絵 (BGRA8、straight alpha)。
#[derive(Debug, Clone, PartialEq)]
pub struct VisImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// キャンバス (プロジェクト解像度) に対する絵の大きさ: 帯 ([`VIS_DEST`]) の半分の解像度。
#[must_use]
pub fn image_size(canvas: (u32, u32)) -> (u32, u32) {
    ((canvas.0 / 2).clamp(64, 1024), (canvas.1 / 8).clamp(32, 256))
}

/// ソノグラムの列のキャッシュ (device ごと)。
#[derive(Default)]
struct SonoCache {
    /// キャッシュが有効な条件 `(hop, fft, height, fmin, fmax, gain)` (変われば作り直す)。
    key: Option<(u64, usize, u32, u32, u32, u32)>,
    /// `(列の番号, 行ごとの強さ 0..1)` (古い順)。列 `k` は絶対サンプル `k * hop` で終わる窓。
    cols: VecDeque<(i64, Vec<f32>)>,
}

/// 絵を描く器 (FFT の plan とソノグラムのキャッシュを持つ)。live / 書き出しで 1 つずつ。
#[derive(Default)]
pub struct VisRenderer {
    planner: RealFftPlanner<f32>,
    plans: HashMap<usize, Arc<dyn RealToComplex<f32>>>,
    sono: HashMap<u64, SonoCache>,
    scratch_in: Vec<f32>,
    scratch_out: Vec<Complex<f32>>,
    /// 抽象図形の音の解析 (device ごと)。
    analyzers: HashMap<u64, analysis::Analyzer>,
}

impl VisRenderer {
    /// `vis` の 1 フレーム。`samples` は絶対サンプル `end` で終わる mono の列 (足りない過去は無音として扱う)、
    /// `song_secs` は曲の時刻 (抽象図形の動きの時計)。
    pub fn picture(
        &mut self,
        vis: &VisualizerFrame,
        samples: &[f32],
        end: u64,
        sample_rate: u32,
        song_secs: f64,
        canvas: (u32, u32),
    ) -> VisPicture {
        match &vis.style {
            VisLook::Meter(st) => VisPicture::Image(Arc::new(self.render(vis, st, samples, end, sample_rate, canvas))),
            VisLook::Figure(st) => {
                let an = self.analyzers.entry(vis.device_id).or_default();
                an.anchor(song_secs, end, sample_rate);
                an.update(samples, end, sample_rate, vis.kind == VisualizerKind::Chord);
                VisPicture::Figure(Arc::new(figure::build(vis.kind, st, an, song_secs, canvas)))
            }
        }
    }

    fn render(&mut self, vis: &VisualizerFrame, st: &VisStyle, samples: &[f32], end: u64, sample_rate: u32, canvas: (u32, u32)) -> VisImage {
        let (w, h) = image_size(canvas);
        let mut img = VisImage { width: w, height: h, bgra: vec![0; (w * h * 4) as usize] };
        let sr = sample_rate.max(1) as f32;
        let sh = Shades::new(st.rgb, st.bg_opacity);
        match vis.kind {
            VisualizerKind::Sonogram => self.draw_sonogram(&mut img, vis.device_id, st, &sh, samples, end, sr),
            VisualizerKind::Waveform => draw_flowing_wave(&mut img, st, &sh, samples, sr),
            VisualizerKind::Spectrum => self.draw_spectrum(&mut img, st, &sh, samples, sr),
            VisualizerKind::Oscilloscope => draw_scope(&mut img, st, &sh, samples, sr),
            // 抽象図形は `picture` が GPU 用に組む。
            _ => {}
        }
        img
    }

    /// 使われなくなった device のキャッシュを捨てる。
    pub fn retain(&mut self, live: impl Fn(u64) -> bool) {
        self.sono.retain(|id, _| live(*id));
        self.analyzers.retain(|id, _| live(*id));
    }

    fn plan(&mut self, n: usize) -> Arc<dyn RealToComplex<f32>> {
        let planner = &mut self.planner;
        Arc::clone(self.plans.entry(n).or_insert_with(|| planner.plan_fft_forward(n)))
    }

    /// `samples` の末尾から `offset_from_end` 戻った所で終わる `n` 点の Hann 窓の振幅スペクトラム
    /// (`n / 2 + 1` 個、0..1 に正規化した振幅)。
    fn spectrum_at(&mut self, samples: &[f32], offset_from_end: usize, n: usize, gain: f32) -> Vec<f32> {
        let plan = self.plan(n);
        self.scratch_in.clear();
        self.scratch_in.resize(n, 0.0);
        let stop = samples.len().saturating_sub(offset_from_end);
        let start = stop.saturating_sub(n);
        let src = &samples[start..stop];
        let pad = n - src.len();
        for (i, x) in src.iter().enumerate() {
            let k = pad + i;
            self.scratch_in[k] = x * gain * crate::master_meter::settings::SpectrumWindow::Hann.coefficient(k, n);
        }
        self.scratch_out.resize(n / 2 + 1, Complex::default());
        if plan.process(&mut self.scratch_in, &mut self.scratch_out).is_err() {
            return vec![0.0; n / 2 + 1];
        }
        // Hann の coherent gain 0.5 と片側の 2 倍で、full scale の正弦波が 1.0 になる。
        let norm = 4.0 / n as f32;
        self.scratch_out.iter().map(|c| c.norm() * norm).collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sonogram(&mut self, img: &mut VisImage, device_id: u64, st: &VisStyle, sh: &Shades, samples: &[f32], end: u64, sr: f32) {
        let (w, h) = (img.width, img.height);
        let hop = ((st.span_secs * sr / w as f32) as u64).max(1);
        let n = (hop as usize * 2).next_power_of_two().clamp(512, 2048);
        let key = (hop, n, h, st.freq_min.to_bits(), st.freq_max.to_bits(), st.gain.to_bits());
        let mut cache = self.sono.remove(&device_id).unwrap_or_default();
        if cache.key != Some(key) {
            cache = SonoCache { key: Some(key), cols: VecDeque::new() };
        }
        let k_end = (end / hop) as i64;
        let k_start = k_end - i64::from(w) + 1;
        while cache.cols.front().is_some_and(|(k, _)| *k < k_start) {
            cache.cols.pop_front();
        }
        // 巻き戻った (再生位置が戻った / 書き出しのやり直し) なら作り直す。
        if cache.cols.back().is_some_and(|(k, _)| *k > k_end) {
            cache.cols.clear();
        }
        let first_new = cache.cols.back().map_or(k_start, |(k, _)| k + 1).max(k_start);
        for k in first_new..=k_end {
            let col_end = (k.max(0) as u64) * hop;
            let offset = end.saturating_sub(col_end) as usize;
            let rows = if offset >= samples.len() {
                vec![0.0; h as usize]
            } else {
                let mags = self.spectrum_at(samples, offset, n, st.gain);
                (0..h).map(|y| intensity(mag_at_row(&mags, y, h, st, n, sr))).collect()
            };
            cache.cols.push_back((k, rows));
        }
        for (k, rows) in &cache.cols {
            let x = (k - k_start) as u32;
            for (y, v) in rows.iter().enumerate() {
                put(img, x, y as u32, sh.at(*v));
            }
        }
        // まだ列の無い左端は背景だけ。
        let filled_from = cache.cols.front().map_or(w, |(k, _)| (k - k_start) as u32);
        for x in 0..filled_from.min(w) {
            for y in 0..h {
                put(img, x, y, sh.at(0.0));
            }
        }
        self.sono.insert(device_id, cache);
    }

    fn draw_spectrum(&mut self, img: &mut VisImage, st: &VisStyle, sh: &Shades, samples: &[f32], sr: f32) {
        let (w, h) = (img.width, img.height);
        let n = MAX_FFT;
        let mags = self.spectrum_at(samples, 0, n, st.gain);
        for x in 0..w {
            // 横 = 周波数 (log)。行の写像を横に使う。
            let v = intensity(mag_at_row(&mags, w - 1 - x, w, st, n, sr));
            let top = ((1.0 - v) * h as f32) as u32;
            for y in 0..h {
                let on = y >= top && v > 0.0;
                put(img, x, y, if on { sh.fg } else { sh.bg });
            }
        }
    }
}

/// 行 `y` (0 = 上、上ほど高い周波数) の帯に入る bin の最大振幅。
fn mag_at_row(mags: &[f32], y: u32, h: u32, st: &VisStyle, n: usize, sr: f32) -> f32 {
    let ratio = st.freq_max / st.freq_min;
    let f_at = |t: f32| st.freq_min * ratio.powf(t);
    let hi = f_at(1.0 - y as f32 / h as f32);
    let lo = f_at(1.0 - (y + 1) as f32 / h as f32);
    let bin = |f: f32| ((f * n as f32 / sr) as usize).min(mags.len().saturating_sub(1));
    let (b0, b1) = (bin(lo), bin(hi).max(bin(lo)));
    mags[b0..=b1].iter().copied().fold(0.0, f32::max)
}

/// 振幅 → 0..1 の強さ (dB で [`FLOOR_DB`]..0 を写す)。
fn intensity(mag: f32) -> f32 {
    if mag <= 0.0 {
        return 0.0;
    }
    ((20.0 * mag.log10() - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

/// 流れる波形: 横 = 時間 (右端がいま)、列ごとの最大振幅を中心から上下に描く。
fn draw_flowing_wave(img: &mut VisImage, st: &VisStyle, sh: &Shades, samples: &[f32], sr: f32) {
    let (w, h) = (img.width, img.height);
    let span = (st.span_secs * sr) as usize;
    let per_col = (span / w as usize).max(1);
    for x in 0..w {
        let from_end = (w - x) as usize * per_col;
        let peak = column_minmax(samples, from_end, per_col, st.gain).map_or(0.0, |(lo, hi)| lo.abs().max(hi.abs()));
        let half = (peak.min(1.0) * h as f32 * 0.5) as i64;
        let mid = i64::from(h / 2);
        for y in 0..h {
            let on = (i64::from(y) - mid).abs() <= half && peak > 0.0;
            put(img, x, y, if on { sh.fg } else { sh.bg });
        }
    }
}

/// オシロ: 直近 `span` の波形をそのまま (列ごとの min..max を縦に結ぶ)。
fn draw_scope(img: &mut VisImage, st: &VisStyle, sh: &Shades, samples: &[f32], sr: f32) {
    let (w, h) = (img.width, img.height);
    let span = ((st.span_secs * sr) as usize).max(w as usize);
    let per_col = (span / w as usize).max(1);
    let to_y = |v: f32| ((0.5 - 0.5 * v.clamp(-1.0, 1.0)) * (h - 1) as f32) as u32;
    let mut prev: Option<u32> = None;
    for x in 0..w {
        let from_end = (w - x) as usize * per_col;
        let (lo, hi) = column_minmax(samples, from_end, per_col, st.gain).unwrap_or((0.0, 0.0));
        let (mut y0, mut y1) = (to_y(hi), to_y(lo));
        // 前の列と線をつなぐ。
        if let Some(p) = prev {
            y0 = y0.min(p);
            y1 = y1.max(p);
        }
        prev = Some(to_y(0.5 * (lo + hi)));
        for y in 0..h {
            let on = y >= y0 && y <= y1;
            put(img, x, y, if on { sh.fg } else { sh.bg });
        }
    }
}

/// 末尾から `from_end` 戻った所から `len` 個の (min, max)。範囲外なら `None`。
fn column_minmax(samples: &[f32], from_end: usize, len: usize, gain: f32) -> Option<(f32, f32)> {
    let start = samples.len().checked_sub(from_end)?;
    let stop = (start + len).min(samples.len());
    let s = &samples[start..stop];
    if s.is_empty() {
        return None;
    }
    let (lo, hi) = s.iter().fold((f32::MAX, f32::MIN), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
    Some((lo * gain, hi * gain))
}

/// 強さ 0..1 → 1 px の色 (BGRA、straight alpha) の表: 前景 `rgb` (不透明度 = 強さ) を背景 (黒、不透明度 `bg`)
/// の上に置いた色を 256 段で持つ。全 pixel で合成の式を解くと 1 枚 1 ms 近くかかっていた (表を引くだけにする)。
struct Shades {
    table: [[u8; 4]; 256],
    /// 強さ 0 / 1 (塗る / 塗らないの 2 値で描く種類が使う)。
    bg: [u8; 4],
    fg: [u8; 4],
}

impl Shades {
    fn new(rgb: [f32; 3], bg: f32) -> Self {
        let mut table = [[0u8; 4]; 256];
        for (i, px) in table.iter_mut().enumerate() {
            let a = i as f32 / 255.0;
            let out_a = a + bg * (1.0 - a);
            if out_a > 0.0 {
                let k = a / out_a;
                let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                *px = [to_u8(rgb[2] * k), to_u8(rgb[1] * k), to_u8(rgb[0] * k), to_u8(out_a)];
            }
        }
        Self { bg: table[0], fg: table[255], table }
    }

    fn at(&self, a: f32) -> [u8; 4] {
        self.table[(a.clamp(0.0, 1.0) * 255.0).round() as usize]
    }
}

fn put(img: &mut VisImage, x: u32, y: u32, px: [u8; 4]) {
    let i = ((y * img.width + x) * 4) as usize;
    if let Some(dst) = img.bgra.get_mut(i..i + 4) {
        dst.copy_from_slice(&px);
    }
}

/// 可視化の絵の合成アイテム (帯 [`VIS_DEST`] に不透明度 1 で置く。透明度は絵の背景と Transform が持つ)。
#[must_use]
pub fn vis_item(texture: daw_ui_renderer::TextureHandle) -> crate::group_compose::CompositeItem {
    crate::group_compose::CompositeItem::Quad {
        texture,
        dest: VIS_DEST,
        alpha: 1.0,
        rotation_radians: 0.0,
        flip_h: false,
        flip_v: false,
    }
}

/// 書き出し: 音声書き出しが WAV の隣に置いた `.vis` sidecar から、出力フレームの時刻で終わる音を引いて描く
/// (WAV のサンプル 0 = 出力フレーム 0。その前の `lead` も使うので、曲の途中からの書き出しでも絵が続きから始まる)。
#[derive(Default)]
pub(crate) struct VisExport {
    /// device id → 全曲の mono (i16 のまま持つ。f32 にすると 4 分の曲で 1 台 46 MB)。
    samples: HashMap<u64, Vec<i16>>,
    /// 描く窓だけを f32 にした作業域。
    window: Vec<f32>,
    /// 列の先頭にある、出力のサンプル 0 より前のサンプル数。
    lead: u64,
    sample_rate: u32,
    renderer: VisRenderer,
    textures: HashMap<u64, (daw_ui_renderer::TextureHandle, u32, u32)>,
}

impl VisExport {
    /// `audio_wav` の隣の sidecar を読む。無い / 読めない → `None` (呼び手は空で代える = 無音の絵)。
    pub(crate) fn load(audio_wav: Option<&std::path::Path>) -> Option<Self> {
        let path = common::vis_sidecar::VisSidecar::sidecar_path(audio_wav?);
        let sidecar = match common::vis_sidecar::VisSidecar::read(&path) {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(error = %e, path = %path.display(), "no visualizer sidecar");
                return None;
            }
        };
        let mut samples: HashMap<u64, Vec<i16>> = sidecar.taps.into_iter().collect();
        // 曲の途中からの書き出しなら、範囲の直前の音を前に継ぎ足す。
        let mut lead = 0;
        if let Some(before) = common::vis_sidecar::VisSidecar::read(&common::vis_sidecar::VisSidecar::lead_path(audio_wav?)).ok()
            && before.sample_rate == sidecar.sample_rate
        {
            lead = before.range_len;
            let n = usize::try_from(lead).unwrap_or(0);
            for (id, mut tap) in before.taps {
                let Some(main) = samples.get_mut(&id) else { continue };
                tap.resize(n, 0); // 余韻を捨てる (範囲の頭に揃える)。
                tap.append(main);
                *main = tap;
            }
        }
        Some(Self { samples, window: Vec::new(), lead, sample_rate: sidecar.sample_rate, renderer: VisRenderer::default(), textures: HashMap::new() })
    }

    /// 出力の先頭から `frame_secs` 秒 (曲の `song_secs` 秒) の `vis` の絵を `canvas` の texture に描いて、その合成アイテムを返す。
    pub(crate) fn item<R: crate::export_layers::ExportCanvas>(
        &mut self,
        vis: &VisualizerFrame,
        frame_secs: f64,
        song_secs: f64,
        project_res: (u32, u32),
        canvas: &mut R,
    ) -> crate::group_compose::CompositeItem {
        let all = self.samples.get(&vis.device_id).map_or(&[][..], Vec::as_slice);
        let end = self.lead + (frame_secs.max(0.0) * f64::from(self.sample_rate)) as u64;
        let stop = usize::try_from(end).unwrap_or(usize::MAX).min(all.len());
        // 描くのに要るのは末尾の「この可視化の時間幅 + FFT の窓」だけ。
        let need = (vis.style.span_secs() * self.sample_rate as f32) as usize + 2 * MAX_FFT;
        let start = stop.saturating_sub(need);
        self.window.clear();
        self.window.extend(all[start..stop].iter().map(|&x| f32::from(x) / f32::from(i16::MAX)));
        let image = match self.renderer.picture(vis, &self.window, end, self.sample_rate.max(1), song_secs, project_res) {
            VisPicture::Image(image) => image,
            VisPicture::Figure(frame) => {
                return crate::group_compose::CompositeItem::Figure { device_id: vis.device_id, frame };
            }
        };
        let handle = match self.textures.get(&vis.device_id) {
            Some(&(h, w, ht)) if (w, ht) == (image.width, image.height) => h,
            _ => {
                if let Some((old, _, _)) = self.textures.remove(&vis.device_id) {
                    canvas.destroy_texture(old);
                }
                let h = canvas.create_texture_bgra(image.width, image.height);
                self.textures.insert(vis.device_id, (h, image.width, image.height));
                h
            }
        };
        canvas.upload_texture_bgra(handle, &image.bgra);
        vis_item(handle)
    }

    pub(crate) fn release<R: crate::export_layers::ExportCanvas>(&mut self, canvas: &mut R) {
        for (_, (h, _, _)) in self.textures.drain() {
            canvas.destroy_texture(h);
        }
    }
}

/// 履歴に持つサンプル数 (最長の時間幅 + FFT の窓)。
fn history_cap(sample_rate: u32) -> usize {
    (MAX_SPAN_SECS * sample_rate as f32) as usize + MAX_FFT
}

/// live: `device_scope_bridge` の slot から可視化の音を読み、device ごとの履歴を持つ。
#[derive(Default)]
pub struct VisLive {
    reader: common::device_scope_bridge::DeviceScopeReader,
    buf: Vec<[f32; 2]>,
    /// device id → (mono の履歴, 履歴の末尾の絶対サンプル位置)。
    history: HashMap<u64, (Vec<f32>, u64)>,
    sample_rate: u32,
    renderer: VisRenderer,
    /// device id → 最後に描いた絵とその条件。音が進まず見た目も同じ (停止中など) なら同じ `Arc` を返し、
    /// compositor の `Arc::ptr_eq` で texture の upload を省かせる。
    shown: HashMap<u64, (ShownKey, VisPicture)>,
}

/// 絵が同じになる条件 (履歴の末尾・種類・見た目・キャンバス・曲の時刻 (抽象図形だけ、秒の bit 列))。
type ShownKey = (u64, VisualizerKind, VisLook, (u32, u32), u64);

impl VisLive {
    /// 届いた分を履歴へ足す (`project` 以外の slot は読み捨てる)。
    pub fn poll(&mut self, h: &common::device_scope_bridge::DeviceScopeBridgeHandle, project: common::protocol::ProjectKey) {
        self.sample_rate = h.sample_rate();
        let cap = history_cap(self.sample_rate.max(1));
        for k in 0..common::device_scope_bridge::MAX_DEVICE_SCOPES {
            self.buf.clear();
            let Some((p, device_id, _)) = self.reader.read(h, k, &mut self.buf) else { continue };
            if p != project || self.buf.is_empty() {
                continue;
            }
            let (hist, end) = self.history.entry(device_id).or_default();
            hist.extend(self.buf.iter().map(|[l, r]| 0.5 * (l + r)));
            *end += self.buf.len() as u64;
            if hist.len() > cap * 2 {
                hist.drain(..hist.len() - cap);
            }
        }
    }

    /// `vis` のいまの絵 (まだ音が届いていなければ無音として描く)。`song_secs` = 再生位置の曲の時刻。
    pub fn picture(&mut self, vis: &VisualizerFrame, song_secs: f64, canvas: (u32, u32)) -> VisPicture {
        let (hist, end) = self.history.get(&vis.device_id).map_or((&[][..], 0), |(h, e)| (h.as_slice(), *e));
        let clock = if vis.kind.is_figure() { song_secs.to_bits() } else { 0 };
        let key = (end, vis.kind, vis.style.clone(), canvas, clock);
        let last = self.shown.get(&vis.device_id);
        if let Some((k, picture)) = last
            && *k == key
        {
            return picture.clone();
        }
        let mut picture = self.renderer.picture(vis, hist, end, self.sample_rate.max(1), song_secs, canvas);
        // 停止中 (曲の時刻が進まない) で音も無いなら、図形は止める: 前の `Arc` を返して GPU に描き直させない。
        if let (VisPicture::Figure(new), Some((k, VisPicture::Figure(old)))) = (&picture, last)
            && new.silent
            && old.silent
            && (k.1, &k.2, k.3, k.4) == (key.1, &key.2, key.3, key.4)
        {
            picture = VisPicture::Figure(Arc::clone(old));
        }
        self.shown.insert(vis.device_id, (key, picture.clone()));
        picture
    }

    /// いま映している device だけを残す。
    pub fn retain(&mut self, live: impl Fn(u64) -> bool) {
        self.history.retain(|id, _| live(*id));
        self.shown.retain(|id, _| live(*id));
        self.renderer.retain(live);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> VisStyle {
        VisStyle { rgb: [1.0, 1.0, 1.0], span_secs: 1.0, freq_min: 40.0, freq_max: 14_000.0, bg_opacity: 0.0, gain: 1.0 }
    }

    /// 1 kHz の正弦波のソノグラムは 1 kHz の行だけが明るい (周波数軸の写像と FFT の正規化の確認)。
    #[test]
    fn sonogram_lights_the_tone_row() {
        let sr = 48_000u32;
        let samples: Vec<f32> = (0..sr).map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / sr as f32).sin() * 0.5).collect();
        let vis = VisualizerFrame { device_id: 1, kind: VisualizerKind::Sonogram, style: VisLook::Meter(style()) };
        let img = VisRenderer::default().render(&vis, &style(), &samples, u64::from(sr), sr, (1920, 1080));
        let (w, h) = (img.width, img.height);
        let x = w - 2;
        let alpha_at = |y: u32| img.bgra[((y * w + x) * 4 + 3) as usize];
        let st = style();
        let t = (1000f32 / st.freq_min).ln() / (st.freq_max / st.freq_min).ln();
        let tone_row = ((1.0 - t) * h as f32) as u32;
        assert!(alpha_at(tone_row) > 200, "1 kHz の行が明るい (alpha {})", alpha_at(tone_row));
        assert!(alpha_at(2) < 120, "高い周波数の行は暗い (alpha {})", alpha_at(2));
    }
}
