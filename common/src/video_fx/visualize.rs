//! 音の可視化 device の表 (`docs/plan_daw_screen_mv.md` P4 の 4 種と、`docs/plan_vis_figures.md` の抽象図形 8 種)。
//!
//! 映すのは device を置いたトラックの post-fader の音 (「Master を映す」で master)。絵は daw_gui の `visualizer` が
//! 描く (計器の 4 種は合成画の下 1/4 の帯、抽象図形は画面全体)。live は `device_scope_bridge` の slot (この device の
//! id)、書き出しは `vis_sidecar` から同じ音を読む。

use super::{ParamKind, Unit, VideoFxCategory, VideoFxDef, VideoFxParam};

/// 可視化の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VisualizerKind {
    /// 流れるソノグラム (横 = 時間、縦 = 周波数)。
    Sonogram,
    /// 流れる波形 (横 = 時間、縦 = 振幅の包絡)。
    Waveform,
    /// 瞬間のスペクトラム。
    Spectrum,
    /// 瞬間の波形 (オシロスコープ)。
    Oscilloscope,
    /// 脈打つ、輪郭の歪む光の玉。
    Orb,
    /// 円周から放射状に伸びる線 (左右対称)。
    Radial,
    /// 音の立ち上がりごとに広がる輪。
    Ripples,
    /// 奥へ流れるソノグラムの山並み。
    Terrain,
    /// 漂い、立ち上がりで弾ける光の粒。
    Particles,
    /// 流れるオーロラ。
    Flow,
    /// 音の波形を遅らせた自分と組み合わせた曲線。
    Lissajous,
    /// 円周の 12 音を、鳴っている音どうしで結ぶ図形。
    Chord,
}

impl VisualizerKind {
    /// 画面全体に出す抽象図形か (そうでない 4 種は下 1/4 の帯に出す計器)。
    #[must_use]
    pub fn is_figure(self) -> bool {
        !matches!(self, Self::Sonogram | Self::Waveform | Self::Spectrum | Self::Oscilloscope)
    }
}

/// 可視化の param。`master` は全種 id 0 (engine が音の取り口を決めるのに読む)。他は種類ごとに
/// 並びが違うので key で引く ([`VideoFxDef::param_index`])。
pub mod vis_param {
    pub const MASTER: u32 = 0;
    pub const HUE: &str = "hue";
    pub const SATURATION: &str = "saturation";
    pub const BRIGHTNESS: &str = "brightness";
    pub const SPAN: &str = "span";
    pub const FREQ_MIN: &str = "freq_min";
    pub const FREQ_MAX: &str = "freq_max";
    pub const BG_OPACITY: &str = "bg_opacity";
    pub const GAIN_DB: &str = "gain_db";
    // 抽象図形だけが持つ param。
    pub const SEED: &str = "seed";
    pub const HUE_B: &str = "hue_b";
    pub const SIZE: &str = "size";
    pub const REACTION: &str = "reaction";
    pub const SPEED: &str = "speed";
    pub const DETAIL: &str = "detail";
    pub const GLOW: &str = "glow";
}

/// `base` の id を `id` に替える (可視化の 4 種で同じ param を別の並びに置くため)。
const fn with_id(id: u32, base: VideoFxParam) -> VideoFxParam {
    VideoFxParam { id, ..base }
}

const VIS_MASTER: VideoFxParam =
    VideoFxParam { id: 0, key: "master", name: "Master を映す", kind: ParamKind::Bool { default: false } };
const VIS_HUE: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::HUE,
    name: "色相",
    kind: ParamKind::Scalar { min: 0.0, max: 360.0, default: 190.0, unit: Unit::Deg },
};
const VIS_SAT: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::SATURATION,
    name: "彩度",
    kind: ParamKind::Scalar { min: 0.0, max: 1.0, default: 0.7, unit: Unit::None },
};
const VIS_BRIGHT: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::BRIGHTNESS,
    name: "明るさ",
    kind: ParamKind::Scalar { min: 0.0, max: 1.0, default: 1.0, unit: Unit::None },
};
const VIS_FMIN: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::FREQ_MIN,
    name: "下の周波数 (Hz)",
    kind: ParamKind::LogScalar { min: 20.0, max: 2000.0, default: 40.0, unit: Unit::None },
};
const VIS_FMAX: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::FREQ_MAX,
    name: "上の周波数 (Hz)",
    kind: ParamKind::LogScalar { min: 1000.0, max: 20000.0, default: 14000.0, unit: Unit::None },
};
const VIS_BG: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::BG_OPACITY,
    name: "背景の不透明度",
    kind: ParamKind::Scalar { min: 0.0, max: 1.0, default: 0.0, unit: Unit::Pct },
};
const VIS_GAIN: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::GAIN_DB,
    name: "ゲイン (dB)",
    kind: ParamKind::Scalar { min: -24.0, max: 24.0, default: 0.0, unit: Unit::None },
};
/// 流れる種類の時間幅 (秒)。
const VIS_SPAN_FLOW: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::SPAN,
    name: "時間幅 (秒)",
    kind: ParamKind::LogScalar { min: 0.5, max: 30.0, default: 6.0, unit: Unit::None },
};
/// オシロの窓 (秒)。
const VIS_SPAN_SCOPE: VideoFxParam = VideoFxParam {
    id: 0,
    key: vis_param::SPAN,
    name: "窓 (秒)",
    kind: ParamKind::LogScalar { min: 0.005, max: 0.2, default: 0.03, unit: Unit::None },
};

pub(super) const SONOGRAM: VideoFxDef = VideoFxDef {
    id: "builtin.video.vis_sonogram",
    name: "Sonogram",
    category: VideoFxCategory::Visualize,
    params: &[
        VIS_MASTER,
        with_id(1, VIS_HUE),
        with_id(2, VIS_SAT),
        with_id(3, VIS_BRIGHT),
        with_id(4, VIS_SPAN_FLOW),
        with_id(5, VIS_FMIN),
        with_id(6, VIS_FMAX),
        with_id(7, VIS_BG),
        with_id(8, VIS_GAIN),
    ],
    passes: &[],
    needs_history: false,
};
pub(super) const WAVEFORM: VideoFxDef = VideoFxDef {
    id: "builtin.video.vis_waveform",
    name: "Waveform",
    category: VideoFxCategory::Visualize,
    params: &[
        VIS_MASTER,
        with_id(1, VIS_HUE),
        with_id(2, VIS_SAT),
        with_id(3, VIS_BRIGHT),
        with_id(4, VIS_SPAN_FLOW),
        with_id(5, VIS_BG),
        with_id(6, VIS_GAIN),
    ],
    passes: &[],
    needs_history: false,
};
pub(super) const SPECTRUM: VideoFxDef = VideoFxDef {
    id: "builtin.video.vis_spectrum",
    name: "Spectrum",
    category: VideoFxCategory::Visualize,
    params: &[
        VIS_MASTER,
        with_id(1, VIS_HUE),
        with_id(2, VIS_SAT),
        with_id(3, VIS_BRIGHT),
        with_id(4, VIS_FMIN),
        with_id(5, VIS_FMAX),
        with_id(6, VIS_BG),
        with_id(7, VIS_GAIN),
    ],
    passes: &[],
    needs_history: false,
};
pub(super) const OSCILLOSCOPE: VideoFxDef = VideoFxDef {
    id: "builtin.video.vis_oscilloscope",
    name: "Oscilloscope",
    category: VideoFxCategory::Visualize,
    params: &[
        VIS_MASTER,
        with_id(1, VIS_HUE),
        with_id(2, VIS_SAT),
        with_id(3, VIS_BRIGHT),
        with_id(4, VIS_SPAN_SCOPE),
        with_id(5, VIS_BG),
        with_id(6, VIS_GAIN),
    ],
    passes: &[],
    needs_history: false,
};

/// 抽象図形 1 種の既定値。並びは全図形で同じ ([`figure_params`])。
struct FigureDefaults {
    /// 2 色のグラデーションの両端 (度)。
    hues: (f32, f32),
    saturation: f32,
    size: f32,
    speed: f32,
    glow: f32,
    /// 「細かさ」の欄: 図形ごとに意味が違うので、名前と範囲 (下, 上, 既定) を持つ。
    detail: (&'static str, f32, f32, f32),
}

/// 抽象図形の param の表 (id は並びの位置)。
const fn figure_params(d: &FigureDefaults) -> [VideoFxParam; 12] {
    const fn scalar(id: u32, key: &'static str, name: &'static str, range: (f32, f32), default: f32) -> VideoFxParam {
        VideoFxParam { id, key, name, kind: ParamKind::Scalar { min: range.0, max: range.1, default, unit: Unit::None } }
    }
    [
        VIS_MASTER,
        VideoFxParam { id: 1, key: vis_param::SEED, name: "シード", kind: ParamKind::Seed { default: 1 } },
        VideoFxParam {
            id: 2,
            key: vis_param::HUE,
            name: "色相 1",
            kind: ParamKind::Scalar { min: 0.0, max: 360.0, default: d.hues.0, unit: Unit::Deg },
        },
        VideoFxParam {
            id: 3,
            key: vis_param::HUE_B,
            name: "色相 2",
            kind: ParamKind::Scalar { min: 0.0, max: 360.0, default: d.hues.1, unit: Unit::Deg },
        },
        scalar(4, vis_param::SATURATION, "彩度", (0.0, 1.0), d.saturation),
        scalar(5, vis_param::BRIGHTNESS, "明るさ", (0.0, 2.0), 1.0),
        scalar(6, vis_param::SIZE, "大きさ", (0.2, 2.0), d.size),
        scalar(7, vis_param::REACTION, "音への反応", (0.0, 2.0), 1.0),
        scalar(8, vis_param::SPEED, "動きの速さ", (0.0, 3.0), d.speed),
        scalar(9, vis_param::DETAIL, d.detail.0, (d.detail.1, d.detail.2), d.detail.3),
        scalar(10, vis_param::GLOW, "光のにじみ", (0.0, 2.0), d.glow),
        VideoFxParam { id: 11, ..VIS_BG },
    ]
}

/// 抽象図形の定義 (絵は daw_gui の `visualizer` が GPU で描くので、パスは持たない)。
const fn figure(id: &'static str, name: &'static str, params: &'static [VideoFxParam]) -> VideoFxDef {
    VideoFxDef { id, name, category: VideoFxCategory::Visualize, params, passes: &[], needs_history: false }
}

pub(super) const ORB: VideoFxDef = figure(
    "builtin.video.vis_orb",
    "Orb",
    &figure_params(&FigureDefaults {
        hues: (196.0, 318.0),
        saturation: 0.78,
        size: 1.0,
        speed: 1.0,
        glow: 1.0,
        detail: ("膜の枚数", 2.0, 12.0, 7.0),
    }),
);
pub(super) const RADIAL: VideoFxDef = figure(
    "builtin.video.vis_radial",
    "Radial",
    &figure_params(&FigureDefaults {
        hues: (28.0, 330.0),
        saturation: 0.85,
        size: 1.0,
        speed: 1.0,
        glow: 0.9,
        detail: ("線の本数", 24.0, 240.0, 120.0),
    }),
);
pub(super) const RIPPLES: VideoFxDef = figure(
    "builtin.video.vis_ripples",
    "Ripples",
    &figure_params(&FigureDefaults {
        hues: (178.0, 262.0),
        saturation: 0.7,
        size: 1.0,
        speed: 1.0,
        glow: 1.0,
        detail: ("輪の縞", 1.0, 8.0, 3.0),
    }),
);
pub(super) const TERRAIN: VideoFxDef = figure(
    "builtin.video.vis_terrain",
    "Terrain",
    &figure_params(&FigureDefaults {
        hues: (312.0, 190.0),
        saturation: 0.8,
        size: 1.0,
        speed: 1.0,
        glow: 1.0,
        detail: ("山並みの列", 12.0, 64.0, 44.0),
    }),
);
pub(super) const PARTICLES: VideoFxDef = figure(
    "builtin.video.vis_particles",
    "Particles",
    &figure_params(&FigureDefaults {
        hues: (42.0, 232.0),
        saturation: 0.75,
        size: 1.0,
        speed: 1.0,
        glow: 1.0,
        detail: ("粒の数", 100.0, 2400.0, 1100.0),
    }),
);
pub(super) const FLOW: VideoFxDef = figure(
    "builtin.video.vis_flow",
    "Flow",
    &figure_params(&FigureDefaults {
        hues: (158.0, 282.0),
        saturation: 0.8,
        size: 1.0,
        speed: 1.0,
        glow: 1.0,
        detail: ("ひだの細かさ", 0.5, 4.0, 1.6),
    }),
);
pub(super) const LISSAJOUS: VideoFxDef = figure(
    "builtin.video.vis_lissajous",
    "Lissajous",
    &figure_params(&FigureDefaults {
        hues: (172.0, 336.0),
        saturation: 0.8,
        size: 1.0,
        speed: 1.0,
        glow: 0.9,
        detail: ("糸の周回数", 2.0, 40.0, 14.0),
    }),
);
pub(super) const CHORD: VideoFxDef = figure(
    "builtin.video.vis_chord",
    "Chord",
    &figure_params(&FigureDefaults {
        hues: (46.0, 262.0),
        saturation: 0.75,
        size: 1.0,
        speed: 1.0,
        glow: 1.0,
        detail: ("残像の数", 0.0, 8.0, 4.0),
    }),
);

/// `plugin_id` が可視化 device ならその種類。
#[must_use]
pub fn visualizer_kind(plugin_id: &str) -> Option<VisualizerKind> {
    use VisualizerKind as K;
    [
        (SONOGRAM.id, K::Sonogram),
        (WAVEFORM.id, K::Waveform),
        (SPECTRUM.id, K::Spectrum),
        (OSCILLOSCOPE.id, K::Oscilloscope),
        (ORB.id, K::Orb),
        (RADIAL.id, K::Radial),
        (RIPPLES.id, K::Ripples),
        (TERRAIN.id, K::Terrain),
        (PARTICLES.id, K::Particles),
        (FLOW.id, K::Flow),
        (LISSAJOUS.id, K::Lissajous),
        (CHORD.id, K::Chord),
    ]
        .into_iter()
        .find_map(|(id, kind)| (id == plugin_id).then_some(kind))
}

/// トラック `track` の、映す (= 音を写す) 可視化 device と種類。無効のトラック (親の無効を含む) と、
/// bypass 中と bypass 中の Parallel の中は除く。engine の tap (compile)・書き出しの録音・GUI の
/// `SetDeviceScopes`・映像の解決 (preview / 書き出し) がこの 1 本を通る (どれかがずれると、映らない
/// device が slot の上限を奪う / preview と書き出しで映るものが変わる)。
pub fn active_visualizers<'a>(
    song: &crate::model::Song,
    track: &'a crate::model::Track,
) -> impl Iterator<Item = (&'a crate::model::PluginInstance, VisualizerKind)> {
    let devices: &[crate::model::Device] = if song.track_effectively_enabled(track.id) { &track.devices } else { &[] };
    crate::model::plugins(devices).filter_map(move |inst| {
        let kind = visualizer_kind(&inst.plugin_id)?;
        (!inst.bypassed && !crate::model::bypassed_by_parallel(devices, inst.id)).then_some((inst, kind))
    })
}

