//! Curve evaluation helpers for automation lanes.
//!
//! Pure functions over `AutomationContent` / `AutomationLane`. No I/O,
//! no allocation, no tracing — safe to call from the audio thread.
//! See `docs/plan_automation.md` §3 / §8.
//!
//! Two main entry points:
//!
//! - [`evaluate_clip`] — evaluate an `AutomationContent` at a clip-local
//!   beat position, returning the interpolated plain-units value.
//! - [`lane_value_at`] — full lookup: walk a lane's clips and return
//!   the curve value at a song-level beat, falling back to
//!   `lane.default_value` when no clip covers the beat or the lane is
//!   disabled.

use crate::mod_plane::ModPlaneRef;
use crate::song_index::CoverIndex;
use crate::model::{
    AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget,
    ClipContent, ContentId, ModParam, ModRouting, ParamRange, Polarity, Song, TrackBuiltinParam, Travel,
};
use std::collections::HashMap;

// ============================================================================
// plain ↔ normalized (0..=1) 変換
// ============================================================================
//
// widget (gui_01) は parameter を 0..=1 の `value_norm` で受け取り、daw_01
// 内部 (`AutomationLane.default_value` / `AutomationPoint.value`) は
// target の plain 単位で持つ。両側で同じ変換を使うため、SSoT として
// ここに集める。

/// Plain (target's native unit) → normalized 0..=1。
/// `PluginParam` の実 min/max を使う range-aware 正規化は [`plain_to_norm_ranged`]
/// (range を渡す daw_gui の `plugin_params` cache 経路) が担う。 こちらの引数なし版は
/// `plugin_range = None` を渡すので `PluginParam` は `clamp(0,1)` のまま — これは
/// plugin param を normalize しない audio engine 経路の意図的挙動 (placeholder では
/// ない。 r.md #8 F: 旧「Phase 2 で置換」コメントは `_ranged` 実装済で stale だった)。
pub fn plain_to_norm(target: &AutomationTarget, plain: f64) -> f32 {
    plain_to_norm_ranged(target, plain, None)
}

/// `plain_to_norm` の range-aware 版 (docs/plan_modulation_followups.md §2)。
/// `PluginParam` は plugin の実 min/max を知る呼び出し側 (daw_gui の
/// `plugin_params` cache) が `plugin_range = Some((min, max))` を渡すと affine
/// `(plain - min) / (max - min)` で正規化する (modulation overlay の色帯 /
/// arrangement automation 曲線の y 位置を正す)。range が無い (= audio engine
/// 経路、`PluginParam` を normalize しない) / 非 `PluginParam` target は
/// `plugin_range` を無視し既存ロジックへ委譲 → 完全回帰。
pub fn plain_to_norm_ranged(
    target: &AutomationTarget,
    plain: f64,
    plugin_range: Option<(f64, f64)>,
) -> f32 {
    target_range(target, plugin_range).to_norm(plain) as f32
}

/// 回転の値域 (radian)。両端は同じ向き。
pub const ROTATION: ParamRange = ParamRange::Linear { lo: -std::f64::consts::PI, hi: std::f64::consts::PI };

/// target の plain 値域と目盛の種類。**正規化の唯一の表** — plain ↔ norm の変換も、オートメーションの点の間の
/// 補間 ([`evaluate_clip`]) もここを引く。`_` を書かない網羅 match (target を足したらここが必ず落ちる)。
///
/// `plugin_range` は `PluginParam` の実 min/max (daw_gui の `plugin_params` cache が渡す)。
/// 無ければ (audio engine 経路) `0..=1` の恒等。
#[must_use]
pub fn target_range(target: &AutomationTarget, plugin_range: Option<(f64, f64)>) -> ParamRange {
    use crate::model::{GroupTransformParam as G, ImageBuiltinParam as I, TextBuiltinParam as X};
    use TrackBuiltinParam as B;
    const UNIT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 1.0 };
    const BIPOLAR: ParamRange = ParamRange::Linear { lo: -1.0, hi: 1.0 };
    match target {
        AutomationTarget::TrackBuiltin(b) => match b {
            // r.md #110: Parallel chain の gain / pan は track volume / pan と同じ値域。
            B::Volume | B::SendGain { .. } | B::ChainGain { .. } | B::ParallelOutGain { .. } => ParamRange::Fader,
            B::Pan | B::ChainPan { .. } => BIPOLAR,
            B::Mute => ParamRange::Toggle,
            // r.md #151: Mix は 0 (原音) 〜 1 (エフェクト後)。
            B::DeviceMix { .. } => ParamRange::Linear { lo: 0.0, hi: 1.0 },
            // r.md #112: クロスオーバー周波数は対数 (値域の SSoT は `SPLIT_FREQ_RANGE`)。
            B::ParallelSplitFreq { .. } => crate::model::SPLIT_FREQ_RANGE,
            // r.md #114: Selector の位置は plain == norm (chain 数に依らず全域を等分)。
            B::ParallelSelect { .. } => UNIT,
        },
        AutomationTarget::PluginParam { .. } => match plugin_range {
            Some((lo, hi)) if hi > lo => ParamRange::Linear { lo, hi },
            _ => UNIT,
        },
        // r.md #129: 値域の SSoT は `NativeParamId::range` / `MasterLimiterParam::range`。
        AutomationTarget::NativeParam { param, .. } => param.range(),
        AutomationTarget::MasterLimiter(p) => p.range(),
        // control の表示レンジ (transport.rs SCRUB_STYLE_BPM / SCRUB_STYLE_TSIG_NUM)。
        AutomationTarget::SongTempo => ParamRange::Linear { lo: 1.0, hi: 400.0 },
        AutomationTarget::SongTimeSigNumerator => ParamRange::Whole { lo: 1.0, hi: 32.0 },
        // r.md #130: 半音 (`crate::transpose::TRANSPOSE_MAX_SEMITONES` が幅の SSoT)。
        AutomationTarget::SongTranspose => {
            let max = f64::from(crate::transpose::TRANSPOSE_MAX_SEMITONES);
            ParamRange::Whole { lo: -max, hi: max }
        }
        AutomationTarget::ImageBuiltin(p) => match p {
            I::Rotation => ROTATION,
            I::X | I::Y | I::W | I::H | I::Opacity => UNIT,
        },
        // px 系 (FontSize / OutlineWidth / Shadow の Offset・Blur) はレーンの値もイベントの値も px の plain なので、
        // 値域も px。インスペクタのスクラブ範囲と同じ (Offset は上下対称)。色 / 位置 / 形は 0..=1。
        // **表示レンジ (`daw_gui::automation_value`) もここを引く** — 別の数字を持つと、表示できる値が変調で
        // 潰れる / レーンの上端に張り付く形で食い違う (§18.2-3)。
        AutomationTarget::TextBuiltin(p) => match p {
            X::Rotation => ROTATION,
            X::FontSize => {
                ParamRange::Linear { lo: f64::from(crate::model::FONT_SIZE_PX_MIN), hi: f64::from(crate::model::FONT_SIZE_PX_MAX) }
            }
            X::OutlineWidth | X::ShadowBlur => ParamRange::Linear { lo: 0.0, hi: 1024.0 },
            X::ShadowOffsetX | X::ShadowOffsetY => ParamRange::Linear { lo: -1024.0, hi: 1024.0 },
            X::X
            | X::Y
            | X::W
            | X::H
            | X::Opacity
            | X::FillR
            | X::FillG
            | X::FillB
            | X::FillA
            | X::OutlineR
            | X::OutlineG
            | X::OutlineB
            | X::OutlineA
            | X::ShadowR
            | X::ShadowG
            | X::ShadowB
            | X::ShadowA => UNIT,
        },
        // Group transform (§4.4): ScaleX/ScaleY は 0.1..=10 の log space。X/Y は元の位置からのずれ (画面の幅 / 高さを 1 と
        // した割合) なので、左右・上下へ同じだけ動ける範囲を取る。
        AutomationTarget::GroupTransform(p) => match p {
            G::Rotation => ROTATION,
            G::ScaleX | G::ScaleY => ParamRange::Log { lo: 0.1, hi: 10.0 },
            G::X | G::Y => BIPOLAR,
            G::AnchorX | G::AnchorY | G::Opacity => UNIT,
        },
        // r.md #89: モジュレーター自身のツマミ。log か恒等かの SSoT は [`mod_param_range`]。
        AutomationTarget::ModSourceParam { param, .. } => {
            mod_param_range(*param).map_or(UNIT, |(lo, hi)| ParamRange::Log { lo, hi })
        }
        AutomationTarget::ModRoutingDepth { .. } => BIPOLAR,
    }
}

/// [`ModParam`] の plain 値域。`Some((min, max))` は **log 正規化** (min > 0 が前提)、
/// `None` は 0..=1 の恒等。`plain_to_norm` / `norm_to_plain` / UI のスクラブレンジが
/// この 1 本を引く (SSoT)。
#[must_use]
pub fn mod_param_range(param: ModParam) -> Option<(f64, f64)> {
    match param {
        // 実効周波数 (Hz)。Free の指定レンジと同じ (`MOD_RATE_HZ_MIN`..=`MOD_RATE_HZ_MAX`)。
        ModParam::Rate => Some((
            f64::from(crate::model::MOD_RATE_HZ_MIN),
            f64::from(crate::model::MOD_RATE_HZ_MAX),
        )),
        ModParam::LfoPhase
        | ModParam::LfoPulseWidth
        | ModParam::LfoShapeAmt
        | ModParam::LfoJitter
        | ModParam::LfoSmooth
        | ModParam::RandomSmooth
        | ModParam::StepsSlew => None,
        // フォロワーの時定数 / ゲイン / 帯域。端点は `common::model` の定数が SSoT で、
        // UI のスクラブレンジも同じ 1 本を引く (数値を写すと、ツマミの端と変調の端が
        // 静かにずれる)。
        ModParam::FollowerAttack | ModParam::FollowerRelease => Some((
            f64::from(crate::model::MOD_FOLLOWER_TIME_MS_MIN),
            f64::from(crate::model::MOD_FOLLOWER_TIME_MS_MAX),
        )),
        ModParam::FollowerGain => Some((
            f64::from(crate::model::MOD_FOLLOWER_GAIN_MIN),
            f64::from(crate::model::MOD_FOLLOWER_GAIN_MAX),
        )),
        ModParam::FollowerHpHz | ModParam::FollowerLpHz => Some((
            f64::from(crate::model::MOD_BAND_HZ_MIN),
            f64::from(crate::model::MOD_BAND_HZ_MAX),
        )),
        // r.md #117: ADSR の時定数 (ms、 対数)。 sustain は 0..=1 の恒等。
        ModParam::AdsrAttack | ModParam::AdsrDecay | ModParam::AdsrRelease => Some((
            f64::from(crate::model::ADSR_TIME_MS_MIN),
            f64::from(crate::model::ADSR_TIME_MS_MAX),
        )),
        ModParam::AdsrSustain => None,
    }
}

/// [`ModParam`] の plain → 正規化 0..=1。log 値域は対数、それ以外は恒等。
/// [`mod_param_plain`] の厳密逆 (`clamp` の外側を除く)。
#[must_use]
pub fn mod_param_norm(param: ModParam, plain: f64) -> f64 {
    match mod_param_range(param) {
        Some((min, max)) => (plain.clamp(min, max) / min).ln() / (max / min).ln(),
        None => plain,
    }
}

/// [`mod_param_norm`] の逆。
#[must_use]
pub fn mod_param_plain(param: ModParam, norm: f64) -> f64 {
    match mod_param_range(param) {
        Some((min, max)) => min * (max / min).powf(norm.clamp(0.0, 1.0)),
        None => norm.clamp(0.0, 1.0),
    }
}

/// Normalized 0..=1 → plain (target's native unit)。`plain_to_norm` の
/// 逆変換。`Mute` は 0.5 を閾値に 0.0 / 1.0 へ snap。
pub fn norm_to_plain(target: &AutomationTarget, norm: f32) -> f64 {
    norm_to_plain_ranged(target, norm, None)
}

/// `norm_to_plain` の range-aware 版 (docs/plan_modulation_followups.md §2) —
/// `plain_to_norm_ranged` の厳密逆。`PluginParam` + `Some((min, max))`(max>min)
/// で `min + norm * (max - min)`、それ以外は既存ロジックへ委譲。
pub fn norm_to_plain_ranged(
    target: &AutomationTarget,
    norm: f32,
    plugin_range: Option<(f64, f64)>,
) -> f64 {
    // 段階式の丸めは値を書く側 (`NativeParams::set`) が行うので、ここは連続のまま返す。
    target_range(target, plugin_range).from_norm(f64::from(norm))
}

/// 線の 1 区間: 点と点の間、または最初の点より手前・最後の点より後ろの平らな所。
#[derive(Debug, Clone, Copy)]
struct Segment {
    /// この区間が続く拍 (中身の拍。始まりを含み、終わりを含まない)。
    start: f64,
    end: f64,
    travel: Travel,
    curve: AutomationCurve,
}

impl Segment {
    /// 中身の拍 `t` がある区間。点が無ければ `None`。区間の形は、入る側 (後ろ) の点が持つ。
    fn find(content: &AutomationContent, range: ParamRange, t: f64) -> Option<Self> {
        // 同じ拍に並んだ点 (縦の段) は、その拍で全部過ぎている。
        let after = content.points.partition_point(|p| p.time_beat <= t);
        let prev = after.checked_sub(1).and_then(|i| content.points.get(i));
        let next = content.points.get(after);
        let (from, to) = (prev.or(next)?, next.or(prev)?);
        Some(Self {
            start: prev.map_or(f64::NEG_INFINITY, |p| p.time_beat),
            end: next.map_or(f64::INFINITY, |p| p.time_beat),
            travel: range.travel(from.value, to.value),
            curve: to.curve,
        })
    }

    #[inline]
    fn covers(&self, t: f64) -> bool {
        self.start <= t && t < self.end
    }

    #[inline]
    fn value(&self, t: f64) -> f64 {
        // 平らな所は、始まりか終わりが無限に遠いことがある。
        let u = if self.travel.is_flat() { 0.0 } else { (t - self.start) / (self.end - self.start) };
        self.travel.at(self.curve.shape(u))
    }
}

/// `content` の線の、拍 `t` (中身の拍) での値 (plain)。点が無ければ `0.0` (呼ぶ側がレーンの既定値を使う)。
///
/// 点の間は、対象の目盛 `range` ([`target_range`]。画面の縦と同じ) の上で、`curve` の形
/// ([`AutomationCurve::shape`]) のとおりに進む。描画 (`daw_gui` の `widgets/arrangement/curve.rs`) も同じ 2 つを
/// 呼ぶので、画面の線がそのまま鳴る。最初の点より手前と最後の点より後ろは、その点の値のまま続く (レーンの既定値に戻るのは
/// クリップの外だけ)。
#[inline]
pub fn evaluate_clip(content: &AutomationContent, range: ParamRange, t: f64) -> f64 {
    Segment::find(content, range, t).map_or(0.0, |s| s.value(t))
}

/// 線の `beat` の所に点を 1 つ足し、その index を返す (同じ拍に点があれば、その後ろ)。線は動かない。
///
/// 弧の一部は弧なので、曲がりを幅で分ければ済む。S 字の一部は S 字では表せないので、真ん中にも点を足して弧 2 つに
/// 分けておく。
pub fn add_point_on_line(content: &mut AutomationContent, range: ParamRange, beat: f64) -> usize {
    let at = content.points.partition_point(|p| p.time_beat <= beat);
    let value = evaluate_clip(content, range, beat);
    let mut curve = AutomationCurve::Linear;
    if let Some([prev, next]) = at.checked_sub(1).and_then(|before| content.points.get_mut(before..=at)) {
        let span = next.time_beat - prev.time_beat;
        let u = (beat - prev.time_beat) / span;
        if u > 0.0 && matches!(next.curve, AutomationCurve::SCurve { .. }) && (u - 0.5).abs() > 1e-9 {
            let time_beat = prev.time_beat + span * 0.5;
            let value = range.between(prev.value, next.value, 0.5);
            let curve;
            (curve, next.curve) = next.curve.split(0.5);
            let id = content.alloc_point_id();
            content.points.insert(at, AutomationPoint { id, time_beat, value, curve });
            return add_point_on_line(content, range, beat);
        }
        if u > 0.0 {
            (curve, next.curve) = next.curve.split(u);
        }
    }
    let id = content.alloc_point_id();
    content.points.insert(at, AutomationPoint { id, time_beat: beat, value, curve });
    at
}

/// content の拍 `from`..`to` で聞こえる線だけを、両端に点を置いた点列にする (拍は `from` から数える)。中身が空なら空。
#[must_use]
pub fn curve_in_window(content: &AutomationContent, range: ParamRange, from: f64, to: f64) -> Vec<AutomationPoint> {
    if content.points.is_empty() {
        return Vec::new();
    }
    let mut cut = content.clone();
    for edge in [from, to] {
        if !cut.points.iter().any(|p| p.time_beat == edge) {
            add_point_on_line(&mut cut, range, edge);
        }
    }
    // 同じ拍に点が並ぶ所 (縦の段) では、`from` は段の後、`to` は段の前の値。
    let first = cut.points.partition_point(|p| p.time_beat <= from) - 1;
    let last = cut.points.partition_point(|p| p.time_beat < to);
    let points = cut.points.get(first..=last).unwrap_or_default();
    points.iter().map(|p| AutomationPoint { time_beat: p.time_beat - from, ..p.clone() }).collect()
}

/// Resolve `lane` at `song_beat` (song timeline). Walks the lane's
/// clips, finds the one (if any) covering `song_beat`, looks up its
/// `AutomationContent` from the song-level `clip_contents` store, and
/// evaluates the curve. Returns `lane.default_value` when:
/// - `lane.enabled == false`, or
/// - no clip covers the beat (gaps / before first / after last), or
/// - the clip's `content_id` resolves to a non-`Automation` variant.
pub fn lane_value_at(
    lane: &AutomationLane,
    clip_contents: &HashMap<ContentId, ClipContent>,
    song_beat: f64,
) -> f64 {
    lane_value_over(lane, &lane.clips, clip_contents, song_beat)
}

/// [`lane_value_at`] の **クリップ列を差し替えられる**形。値の決め方 (bypass /
/// 窓の外 / content 不在 / point 0 個 → `default_value`、さもなくば content 原点
/// 基準の curve 評価) は完全に同じで、走査する `clips` だけが引数になる。
///
/// r.md #87 クリップランチャー: レーン行の主導権がランチャーへ移ると、値の供給元が
/// `lane.clips` (アレンジ) から `lane.session_clips` の 1 セルへ切り替わる。判定規則を
/// 2 本に割らないため、**両方がこの 1 本を通る** (`lane_value_at` はアレンジ側の
/// 薄いラッパ)。`beat` は `clips` の座標系の拍 — アレンジなら song 拍、セルなら
/// セル内の位相 (セルの `start_beat` は常に 0)。
pub fn lane_value_over(
    lane: &AutomationLane,
    clips: &[AutomationClip],
    clip_contents: &HashMap<ContentId, ClipContent>,
    beat: f64,
) -> f64 {
    lane_value_in_clip(lane, clip_covering(clips, beat), clip_contents, beat)
}

/// [`lane_value_over`] の **`beat` を覆う clip を引き済み**の形。RT は lane の clip 索引
/// ([`crate::song_index::LaneView::arrangement_clip`]) で引いた clip を渡し、clip 列を舐めない。
pub fn lane_value_in_clip(
    lane: &AutomationLane,
    clip: Option<&AutomationClip>,
    clip_contents: &HashMap<ContentId, ClipContent>,
    beat: f64,
) -> f64 {
    LaneReader::new(lane, clip_contents).value(clip, beat)
}

/// 1 本のレーンの値を続けて引く読み口 (値の決め方の本体)。中身と区間は、`beat` がそこを出るまで引き直さないので、音量の
/// ように 1 サンプルずつ引いても軽い。確保なし。
#[derive(Debug, Clone)]
pub struct LaneReader<'a> {
    lane: &'a AutomationLane,
    clip_contents: &'a HashMap<ContentId, ClipContent>,
    held: Option<(ContentId, Segment)>,
}

impl<'a> LaneReader<'a> {
    #[must_use]
    pub fn new(lane: &'a AutomationLane, clip_contents: &'a HashMap<ContentId, ClipContent>) -> Self {
        Self { lane, clip_contents, held: None }
    }

    /// `beat` を覆う `clip` の線の値。クリップの外・点の無い中身・無効なレーンは、レーンの既定値。
    pub fn value(&mut self, clip: Option<&AutomationClip>, beat: f64) -> f64 {
        let Some(clip) = clip.filter(|_| self.lane.enabled) else {
            return self.lane.default_value;
        };
        // r.md #44: curve 上の位置は clip 開始ではなく **content 原点** 基準
        // (左端 trim した clip は窓の分だけ curve の先を見せる)。
        let t = clip.song_to_content_beat(beat);
        if !matches!(&self.held, Some((id, s)) if *id == clip.content_id && s.covers(t)) {
            self.held = match self.clip_contents.get(&clip.content_id) {
                Some(ClipContent::Automation(auto)) => Segment::find(auto, target_range(&self.lane.target, None), t),
                _ => None,
            }
            .map(|s| (clip.content_id, s));
        }
        self.held.as_ref().map_or(self.lane.default_value, |(_, s)| s.value(t))
    }
}

/// `docs/plan_modulation_routing_redesign.md` §3: the summed **normalized**
/// (`0..=1` domain) modulation offset applied to `target` by every `ModRouting`
/// in `routings` whose `target` matches. **lane 非依存** — `routings` is a
/// `Track.mod_routings` / `Song.song_mod_routings` slice, not tied to any lane.
///
/// ```text
/// offset = Σ routings(target match): s = clamp(scalar(source_id), 0..1)
///          Unipolar => depth*s,  Bipolar => depth*(2s - 1)
/// ```
///
/// The offset is a fraction of the target's range, so a given `depth` means the
/// same fraction across heterogeneous targets (volume `0..2`, rotation
/// `-π..π`, image x `0..1`). `scalar` resolves a `ModRouting::source_id` to its
/// latest value — 実体は [`crate::mod_plane::ModPlane`] (live は engine が publish
/// した面、書き出しは焼いた sidecar)。Returns `0.0` when no routing matches.
/// Pure / RT-safe.
pub fn modulation_offset_norm(
    target: &AutomationTarget,
    routings: &[ModRouting],
    scalar: impl Fn(u32) -> Option<f32>,
) -> f32 {
    modulation_offset_norm_with(target, routings, scalar, |r| r.depth)
}

/// [`modulation_offset_norm`] の **深さも解決する**版 (r.md #89 Q9)。
///
/// 深さは `AutomationTarget::ModRoutingDepth { routing_id }` を指す変調と
/// オートメーションレーンで動く。`depth` はその実効値を返す resolver で、
/// 動かない変調では `r.depth` をそのまま返す。合成そのものは 1 本のままにして、
/// 「深さがどこから来るか」だけを差し替える (SSoT)。
///
/// r.md #115: **バイパスはここ 1 箇所で除外する**。 `!r.enabled` の routing と、 `scalar` が
/// `None` を返す source (= 評価計画に無い: `ModSource::enabled == false`、 または面に
/// 未掲載) の routing は和に加わらない。 0 を足すのではなく **飛ばす** — Bipolar は
/// scalar 0 でも `-depth` を出すので、 0 扱いではバイパスにならない。
pub fn modulation_offset_norm_with(
    target: &AutomationTarget,
    routings: &[ModRouting],
    scalar: impl Fn(u32) -> Option<f32>,
    depth: impl Fn(&ModRouting) -> f32,
) -> f32 {
    modulation_offset_norm_over(routings.iter().filter(|r| &r.target == target), scalar, depth)
}

/// [`modulation_offset_norm_with`] の **target で絞り済みの routing** を受け取る形 (合成の本体)。
/// RT は置き場の索引 ([`crate::song_index::ParamStore::routings_for`]) で絞った列を渡し、置き場の全件を舐めない。
pub fn modulation_offset_norm_over<'r>(
    routings: impl IntoIterator<Item = &'r ModRouting>,
    scalar: impl Fn(u32) -> Option<f32>,
    depth: impl Fn(&ModRouting) -> f32,
) -> f32 {
    let mut sum = 0.0f32;
    for r in routings {
        if !r.enabled {
            continue;
        }
        let Some(s) = scalar(r.source_id) else {
            continue;
        };
        let s = s.clamp(0.0, 1.0);
        let d = depth(r);
        sum += match r.polarity {
            Polarity::Unipolar => d * s,
            Polarity::Bipolar => d * (2.0 * s - 1.0),
        };
    }
    sum
}

/// `docs/plan_modulation_routing_redesign.md` §3.1: the **effective plain-units
/// value** of a non-plugin `target` = `base` (the model value or automation
/// curve value) moved by `modulation_offset_norm` ([`ParamRange::modulated`]:
/// on the target's own scale, except volume, which moves in amplitude).
///
/// With no matching routing this returns `base` unchanged (no normalize
/// round-trip), so unmodulated params are bit-for-bit unaffected. Used for
/// track-builtin / image / text / group / song targets where the daw owns the
/// final value. Plugin params instead send `modulation_offset_norm` to the
/// plugin host (CLAP `param_mod`) — see the plan §3.2. Pure / RT-safe.
pub fn apply_modulation(
    target: &AutomationTarget,
    base: f64,
    routings: &[ModRouting],
    scalar: impl Fn(u32) -> Option<f32>,
) -> f64 {
    apply_modulation_with(target, base, routings, scalar, |r| r.depth)
}

/// [`apply_modulation`] の **深さも解決する**版 (r.md #89 Q9)。
pub fn apply_modulation_with(
    target: &AutomationTarget,
    base: f64,
    routings: &[ModRouting],
    scalar: impl Fn(u32) -> Option<f32>,
    depth: impl Fn(&ModRouting) -> f32,
) -> f64 {
    apply_modulation_over(target, base, routings.iter().filter(|r| &r.target == target), scalar, depth)
}

/// [`apply_modulation_with`] の **`target` を指す routing だけ** を受け取る形 (本体)。
pub fn apply_modulation_over<'r, I>(
    target: &AutomationTarget,
    base: f64,
    routings: I,
    scalar: impl Fn(u32) -> Option<f32>,
    depth: impl Fn(&ModRouting) -> f32,
) -> f64
where
    I: IntoIterator<Item = &'r ModRouting>,
    I::IntoIter: Clone,
{
    let routings = routings.into_iter();
    // routing が 1 本も無い target は正規化の往復もしない (未変調の値を bit 単位で変えない)。
    if routings.clone().next().is_none() {
        return base;
    }
    let offset = modulation_offset_norm_over(routings, scalar, depth);
    target_range(target, None).modulated(base, f64::from(offset))
}

/// `target` に掛かっている変調を足した今の値 (画面の「今の値」)。`target` を指す有効な routing が無ければ `None`。
/// `plugin_range` は `PluginParam` の実 min/max。
#[must_use]
pub fn modulated_value_with_plane(
    target: &AutomationTarget,
    base: f64,
    routings: &[ModRouting],
    plane: ModPlaneRef<'_>,
    plugin_range: Option<(f64, f64)>,
) -> Option<f64> {
    routings.iter().any(|r| r.enabled && &r.target == target).then(|| {
        let offset = modulation_offset_norm_with(target, routings, |id| plane.scalar_opt(id), |r| {
            plane.depth(r.id).unwrap_or(r.depth)
        });
        target_range(target, plugin_range).modulated(base, f64::from(offset))
    })
}

/// [`apply_modulation`] resolving modulator scalars from an **id キーの値面**
/// ([`ModPlaneRef`], `docs/plan_rmd_88_89_cross_modulation.md` §4-2)。
///
/// 旧 `apply_modulation_with_scalars(song, ..)` は `Song::mod_sources` を
/// `position(|m| m.id == source_id)` で走査していた。per-sample 経路
/// (`daw_audio::automation::fill_track_param_ramps`) に乗る探索なのに、
/// 走査対象が `String` / `Vec` を抱えた太い struct だった。値面が id を
/// 自分で持つようになったので `song` 引数ごと消える。
pub fn apply_modulation_with_plane(
    target: &AutomationTarget,
    base: f64,
    routings: &[ModRouting],
    plane: ModPlaneRef<'_>,
) -> f64 {
    // r.md #89 Q9: 深さが動く変調は面が持つ実効値を使う (動かない変調はモデル値)。
    apply_modulation_with(target, base, routings, |source_id| plane.scalar_opt(source_id), |r| {
        plane.depth(r.id).unwrap_or(r.depth)
    })
}

/// Phase 5 Step 5.2 (`docs/plan_automation.md` §10): evaluate the song-level
/// tempo at the given `beat` position。 SongTempo lane が存在し enabled なら
/// その curve eval 結果を return、 無ければ `song.bpm` を constant として
/// return。 audio thread が buffer 頭で呼び、 結果を `current_bpm` として
/// 当該 buffer の sample-to-beat 変換 / set_pd_transport / automation ramp
/// 等に渡す。 RT 安全 (= heap alloc 無し、 lane_value_at の浮動小数演算のみ)。
///
/// `beat` は累積 beat-domain playhead (= engine が integrate 維持)。
///
/// **ランチャーの走行状態は見ない** (`lane.clips` = アレンジのカーブだけを引く)。
/// テンポ / 拍子レーンにセルは置けないので、見るべきものが無い — 判定の SSoT は
/// [`AutomationTarget::accepts_launcher_cells`]。
pub fn evaluate_song_tempo(song: &Song, beat: f64) -> f32 {
    song_tempo_in_clip(song, song_tempo_lane(song).map(|l| (l, clip_covering(&l.clips, beat))), beat)
}

/// テンポを決める lane (`song_lanes` の並び順で最初の有効な `SongTempo`)。
#[must_use]
pub fn song_tempo_lane(song: &Song) -> Option<&AutomationLane> {
    song.song_lanes.iter().find(|l| l.enabled && matches!(l.target, AutomationTarget::SongTempo))
}

/// テンポカーブの読み口: テンポを決める lane と、その clip の索引を 1 度だけ作る。刻みで積分するループや、描画で
/// 拍ごとに何度も引く呼び出し元が、評価のたびに `song_lanes` と clip 列を舐めないための形 (1 回だけ引くなら
/// [`evaluate_song_tempo`]、RT は置き場の索引 [`crate::song_index::LaneView`] で引く)。
#[derive(Debug, Clone)]
pub struct SongTempoCurve<'a> {
    song: &'a Song,
    lane: Option<(&'a AutomationLane, CoverIndex)>,
}

impl<'a> SongTempoCurve<'a> {
    #[must_use]
    pub fn of(song: &'a Song) -> Self {
        let lane = song_tempo_lane(song)
            .map(|l| (l, CoverIndex::build(l.clips.iter().map(|c| (c.start_beat, c.start_beat + c.length_beats)))));
        Self { song, lane }
    }

    /// 有効なテンポ lane を持つか (無ければ全拍 `song.bpm`)。
    #[must_use]
    pub fn is_automated(&self) -> bool {
        self.lane.is_some()
    }

    /// `beat` のテンポ ([`evaluate_song_tempo`] と同じ値)。
    #[must_use]
    pub fn at(&self, beat: f64) -> f32 {
        let lane = self.lane.as_ref().map(|(l, cover)| (*l, cover.first_covering(beat).and_then(|i| l.clips.get(i))));
        song_tempo_in_clip(self.song, lane, beat)
    }
}

/// [`song_tempo_at`] の **`beat` を覆う clip を引き済み**の形 (RT は lane の clip 索引で引く)。
pub fn song_tempo_in_clip(song: &Song, lane: Option<(&AutomationLane, Option<&AutomationClip>)>, beat: f64) -> f32 {
    let Some((lane, clip)) = lane else {
        return song.bpm;
    };
    let v = lane_value_in_clip(lane, clip, &song.clip_contents, beat) as f32;
    // SongTempo の plain value は BPM (= song.bpm と同単位)。 sanity
    // clamp: 1 BPM 未満は不正 (divide by zero リスク)、 上限 1000 BPM
    // で防御 (= 通常 user は 20..=300 程度)。 NaN/Inf は clamp を
    // 素通りするので finite チェックを先に行い、 song.bpm へ fallback。
    if !v.is_finite() {
        return song.bpm;
    }
    v.clamp(1.0, 1000.0)
}

/// 有効な SongTempo オートメーションレーンを持つか。
///
/// 持たない曲では拍↔サンプルが線形なので、[`beats_to_samples`] /
/// [`samples_to_beats`] の 1/64 拍刻み積分 (= `O(拍数)`) を丸ごと省ける。
/// ルーラードラッグのように **毎フレーム** 換算する呼び出し元があるので、
/// この早期パスは実用上必須 (長い曲では 1 回あたり数万反復になる)。
#[must_use]
pub fn has_song_tempo_automation(song: &Song) -> bool {
    song_tempo_lane(song).is_some()
}

/// SongTempo カーブを積分して、 song の beat 位置 `target_beat` が出力 sample
/// 何個目に当たるかを返す。 constant-bpm なら `target_beat * 60*SR/bpm` に一致。
/// オフライン書き出し (WAV / 動画) が、 tempo automation を持つ曲を **再生と同じ
/// 尺** で焼くために使う (live engine は buffer 毎に integrate する。 これはその
/// オフライン等価)。 1/64 拍刻みで数値積分する **off-RT 専用** (audio callback から
/// 呼ばない — ループ回数が target_beat に比例する)。
#[must_use]
pub fn beats_to_samples(song: &Song, sample_rate: u32, target_beat: f64) -> u64 {
    if target_beat.is_nan() || target_beat <= 0.0 || sample_rate == 0 {
        return 0;
    }
    // 壊れた値で下の積分が終わらなくならないように、曲の長さの上限で止める。
    let target_beat = target_beat.min(crate::timing::MAX_SONG_BEATS);
    let sr = f64::from(sample_rate);
    // テンポカーブが無ければ線形 (積分と厳密に一致する閉形式)。
    let curve = SongTempoCurve::of(song);
    if !curve.is_automated() {
        let bpm = f64::from(song.bpm.clamp(1.0, 1000.0));
        return (target_beat * 60.0 * sr / bpm).round() as u64;
    }
    let mut beat = 0.0_f64;
    let mut samples = 0.0_f64;
    const STEP: f64 = 1.0 / 64.0;
    while beat < target_beat {
        // テンポは [1, 1000] に clamp 済 (0 除算なし)。
        let bpm = f64::from(curve.at(beat));
        let dbeat = STEP.min(target_beat - beat);
        samples += dbeat * 60.0 * sr / bpm;
        beat += dbeat;
    }
    samples.round() as u64
}

/// [`beats_to_samples`] の逆: 出力 sample `target_sample` の song beat 位置を、
/// tempo カーブを積分して返す。 曲中から始まる range 書き出しで beat 累算器の初期値
/// を求めるのに使う。 off-RT 専用。
#[must_use]
pub fn samples_to_beats(song: &Song, sample_rate: u32, target_sample: u64) -> f64 {
    if target_sample == 0 || sample_rate == 0 {
        return 0.0;
    }
    let sr = f64::from(sample_rate);
    let target = target_sample as f64;
    // テンポカーブが無ければ線形 ([`beats_to_samples`] と同じ早期パス)。
    let curve = SongTempoCurve::of(song);
    if !curve.is_automated() {
        let bpm = f64::from(song.bpm.clamp(1.0, 1000.0));
        return target * bpm / (60.0 * sr);
    }
    let mut beat = 0.0_f64;
    let mut samples = 0.0_f64;
    let chunk = (sr / 64.0).max(1.0);
    while samples < target {
        let bpm = f64::from(curve.at(beat));
        let dsamp = chunk.min(target - samples);
        beat += dsamp * bpm / (60.0 * sr);
        samples += dsamp;
    }
    beat
}

/// Find the `AutomationClip` whose half-open range
/// `[start_beat, start_beat + length_beats)` contains `song_beat`.
/// Returns the *first* match — overlapping clips on the same lane are
/// not expected in practice but are tolerated.
pub(crate) fn clip_covering(clips: &[AutomationClip], song_beat: f64) -> Option<&AutomationClip> {
    clips.iter().find(|c| c.covers(song_beat))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
        AutomationTarget, TrackBuiltinParam,
    };

    /// 目盛が 0..=1 の等間隔の対象 (不透明度など)。
    const UNIT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 1.0 };

    fn pt(t: f64, v: f64, curve: AutomationCurve) -> AutomationPoint {
        AutomationPoint {
            id: 0,
            time_beat: t,
            value: v,
            curve,
        }
    }

    /// プラグイン param の「今の値」は、その param の実 min/max の幅に対する割合で動く (値域 0..=100 の 80 に
    /// 深さ 0.1 なら 90。値域を渡さず 0..=1 とみなすと上端に張り付く)。
    #[test]
    fn modulated_value_uses_the_real_range_of_a_plugin_param() {
        let target = AutomationTarget::PluginParam { device_id: 7, param_id: 3, legacy_device_index: None };
        let routing = ModRouting {
            id: 1,
            target: target.clone(),
            source_id: 5,
            depth: 0.1,
            polarity: crate::model::Polarity::Unipolar,
            enabled: true,
        };
        let mut plane = crate::mod_plane::ModPlane::with_capacity(1, 0);
        plane.push(5, 1.0);
        let at = |routings: &[ModRouting]| modulated_value_with_plane(&target, 80.0, routings, plane.as_ref(), Some((0.0, 100.0)));
        assert!((at(&[routing]).unwrap() - 90.0).abs() < 1e-3);
        assert_eq!(at(&[]), None, "変調が無ければ印も出さない");
    }

    #[test]
    fn empty_content_returns_zero() {
        let c = AutomationContent::default();
        assert_eq!(evaluate_clip(&c, UNIT, 0.0), 0.0);
        assert_eq!(evaluate_clip(&c, UNIT, 5.0), 0.0);
    }

    #[test]
    fn single_point_returns_constant() {
        let c = AutomationContent {
            next_point_id: 0,
            points: vec![pt(2.0, 0.42, AutomationCurve::Linear)],
        };
        assert_eq!(evaluate_clip(&c, UNIT, 0.0), 0.42);
        assert_eq!(evaluate_clip(&c, UNIT, 2.0), 0.42);
        assert_eq!(evaluate_clip(&c, UNIT, 100.0), 0.42);
    }

    #[test]
    fn linear_interpolates_midpoint() {
        let c = AutomationContent {
            next_point_id: 0,
            points: vec![
                pt(0.0, 0.0, AutomationCurve::Linear),
                pt(4.0, 1.0, AutomationCurve::Linear),
            ],
        };
        assert!((evaluate_clip(&c, UNIT, 2.0) - 0.5).abs() < 1e-9);
        assert!((evaluate_clip(&c, UNIT, 1.0) - 0.25).abs() < 1e-9);
    }

    #[test]
    fn group_transform_scale_norm_is_exact_inverse() {
        use crate::model::GroupTransformParam as G;
        // ScaleX/ScaleY は 0.1..=10 の log space。plain→norm→plain が元値へ
        // 戻らないと automation point が drift する (recon risk)。norm は pipeline
        // 上 f32 で持つので相対許容で判定 (ln(100) 倍の増幅を考慮)。
        for param in [G::ScaleX, G::ScaleY] {
            let target = AutomationTarget::GroupTransform(param);
            for plain in [0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 10.0] {
                let norm = plain_to_norm(&target, plain);
                let back = norm_to_plain(&target, norm);
                assert!(
                    (back / plain - 1.0).abs() < 1e-5,
                    "scale round-trip drift: {plain} -> {norm} -> {back}"
                );
            }
            // 等倍 1.0 は log space の中点 norm 0.5。
            assert!((f64::from(plain_to_norm(&target, 1.0)) - 0.5).abs() < 1e-6);
        }
    }

    #[test]
    fn group_transform_identity_and_rotation_norm() {
        use crate::model::GroupTransformParam as G;
        // アンカー / Opacity は 0..=1 恒等。位置は -1..=1 (0 = 動かさない = 真ん中)。
        for param in [G::AnchorX, G::AnchorY, G::Opacity] {
            let target = AutomationTarget::GroupTransform(param);
            assert!((f64::from(plain_to_norm(&target, 0.3)) - 0.3).abs() < 1e-5);
            assert!((norm_to_plain(&target, 0.3) - 0.3).abs() < 1e-5);
        }
        for param in [G::X, G::Y] {
            let target = AutomationTarget::GroupTransform(param);
            for (plain, norm) in [(-1.0, 0.0), (0.0, 0.5), (0.3, 0.65), (1.0, 1.0)] {
                assert!((f64::from(plain_to_norm(&target, plain)) - norm).abs() < 1e-6, "{plain}");
            }
        }
        // Rotation は Pan idiom: 0 rad → norm 0.5、round-trip 厳密。
        let rot = AutomationTarget::GroupTransform(G::Rotation);
        assert!((f64::from(plain_to_norm(&rot, 0.0)) - 0.5).abs() < 1e-6);
        let back = norm_to_plain(&rot, plain_to_norm(&rot, 1.234));
        assert!((back - 1.234).abs() < 1e-5);
    }

    #[test]
    fn plugin_param_ranged_normalizes_with_real_minmax() {
        // docs/plan_modulation_followups.md §2: PluginParam は identity
        // placeholder でなく実 min/max で affine 正規化される (range が渡された
        // とき)。audio engine 経路 (range = None) と非 PluginParam target は不変。
        let target = AutomationTarget::PluginParam {
            device_id: 0,
            param_id: 7,
            legacy_device_index: None,
        };
        let range = Some((20.0_f64, 20_000.0_f64));
        // 端点 + 中点 (20..20000 の 10010 = 中点)。
        assert!(plain_to_norm_ranged(&target, 20.0, range).abs() < 1e-6);
        assert!((plain_to_norm_ranged(&target, 20_000.0, range) - 1.0).abs() < 1e-6);
        let mid = plain_to_norm_ranged(&target, 10_010.0, range);
        assert!((f64::from(mid) - 0.5).abs() < 1e-3, "mid norm {mid}");
        // round-trip。
        let back = norm_to_plain_ranged(&target, mid, range);
        assert!((back - 10_010.0).abs() < 1.0, "round-trip {back}");
        // range 無し → 旧 identity placeholder (clamp 0..1) を維持 = audio 経路不変。
        assert!((f64::from(plain_to_norm_ranged(&target, 0.3, None)) - 0.3).abs() < 1e-6);
        assert!((plain_to_norm_ranged(&target, 5.0, None) - 1.0).abs() < 1e-6); // clamp
        // degenerate range (min == max) は無視して placeholder へ (0 除算回避)。
        let degen = Some((1.0, 1.0));
        assert!((f64::from(plain_to_norm_ranged(&target, 0.3, degen)) - 0.3).abs() < 1e-6);
        // 非 PluginParam target は range を無視する (音量はフェーダーの目盛のまま)。
        let vol = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
        assert!((f64::from(plain_to_norm_ranged(&vol, 1.0, Some((0.0, 100.0)))) - 0.89).abs() < 1e-6);
        assert!((norm_to_plain_ranged(&vol, 0.79, Some((0.0, 100.0))) - 0.5012).abs() < 1e-3, "-6 dB");
    }

    #[test]
    fn song_level_and_font_size_norm_ranges() {
        use crate::model::TextBuiltinParam as T;
        // SongTempo (1..400): norm 端点と round-trip。旧 placeholder では
        // plain_to_norm が常に 0 を返し tempo automation/変調が壊れていた。
        let tempo = AutomationTarget::SongTempo;
        assert!((f64::from(plain_to_norm(&tempo, 1.0)) - 0.0).abs() < 1e-6);
        assert!((f64::from(plain_to_norm(&tempo, 400.0)) - 1.0).abs() < 1e-6);
        for plain in [1.0, 60.0, 120.0, 174.0, 400.0] {
            let back = norm_to_plain(&tempo, plain_to_norm(&tempo, plain));
            assert!((back - plain).abs() < 0.05, "tempo round-trip: {plain} -> {back}");
        }
        // SongTimeSigNumerator (1..32)。
        let tsig = AutomationTarget::SongTimeSigNumerator;
        assert!((norm_to_plain(&tsig, 0.0) - 1.0).abs() < 1e-6);
        assert!((norm_to_plain(&tsig, 1.0) - 32.0).abs() < 1e-6);
        // TextBuiltin FontSize (1..4096, px)。
        let fs = AutomationTarget::TextBuiltin(T::FontSize);
        assert!((f64::from(plain_to_norm(&fs, 1.0)) - 0.0).abs() < 1e-6);
        for plain in [1.0, 12.0, 48.0, 256.0, 4096.0] {
            let back = norm_to_plain(&fs, plain_to_norm(&fs, plain));
            assert!((back - plain).abs() < 0.5, "font-size round-trip: {plain} -> {back}");
        }
        // 他の TextBuiltin (X 等) は従来どおり 0..=1 恒等。
        let tx = AutomationTarget::TextBuiltin(T::X);
        assert!((norm_to_plain(&tx, 0.3) - 0.3).abs() < 1e-6);
    }

    /// 設計書 §18.2-3: Text の px 系 (Outline Width / Shadow Offset / Shadow Blur) は、レーンの値もイベントの値も
    /// px の plain。正規化が 0..=1 の恒等だと、変調を 1 本刺しただけで素の値が 1 px に潰れる
    /// (`apply_modulation_with_plane` が plain → norm → plain を往復する)。
    #[test]
    fn text_px_params_normalize_over_their_px_range() {
        use crate::model::{ModRouting, Polarity, TextBuiltinParam as T};
        for (param, plain) in [(T::OutlineWidth, 8.0), (T::ShadowBlur, 24.0), (T::ShadowOffsetX, -12.0), (T::ShadowOffsetY, 30.0)] {
            let target = AutomationTarget::TextBuiltin(param);
            let back = norm_to_plain(&target, plain_to_norm(&target, plain));
            assert!((back - plain).abs() < 1e-3, "{param:?}: {plain} px -> {back}");
            let idle = ModRouting { id: 1, target: target.clone(), source_id: 9, depth: 0.5, polarity: Polarity::Unipolar, enabled: false };
            let modulated = apply_modulation_with_plane(&target, plain, std::slice::from_ref(&idle), ModPlaneRef::default());
            assert!((modulated - plain).abs() < 1e-3, "{param:?}: 効いていない変調で {plain} px -> {modulated}");
        }
    }

    #[test]
    fn before_first_clamps_to_first_value() {
        let c = AutomationContent {
            next_point_id: 0,
            points: vec![
                pt(2.0, 0.5, AutomationCurve::Linear),
                pt(4.0, 1.0, AutomationCurve::Linear),
            ],
        };
        assert!((evaluate_clip(&c, UNIT, 0.0) - 0.5).abs() < 1e-9);
        assert!((evaluate_clip(&c, UNIT, 1.99) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn after_last_clamps_to_last_value() {
        let c = AutomationContent {
            next_point_id: 0,
            points: vec![
                pt(0.0, 0.0, AutomationCurve::Linear),
                pt(4.0, 1.0, AutomationCurve::Linear),
            ],
        };
        assert!((evaluate_clip(&c, UNIT, 4.0) - 1.0).abs() < 1e-9);
        assert!((evaluate_clip(&c, UNIT, 100.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn hold_does_not_interpolate_within_segment() {
        // Hold says: previous value holds until *this* point, then
        // jumps. Inside the segment we should still see the previous
        // value (a), and the next segment starts from b at t = next.
        let c = AutomationContent {
            next_point_id: 0,
            points: vec![
                pt(0.0, 0.2, AutomationCurve::Linear),
                pt(4.0, 0.8, AutomationCurve::Hold),
            ],
        };
        assert!((evaluate_clip(&c, UNIT, 1.0) - 0.2).abs() < 1e-9);
        assert!((evaluate_clip(&c, UNIT, 3.99) - 0.2).abs() < 1e-9);
        // At and past t == 4.0 we clamp to the last point's value.
        assert!((evaluate_clip(&c, UNIT, 4.0) - 0.8).abs() < 1e-9);
    }

    /// 2 点の間は、形の割合だけ **対象の目盛の上で** 進む。周波数なら 1 拍に同じオクターブ数ずつ動く。
    #[test]
    fn values_move_along_the_scale_of_the_target() {
        let at = |range: ParamRange, (a, b): (f64, f64), curve, beat: f64| {
            let c = AutomationContent { next_point_id: 0, points: vec![pt(0.0, a, AutomationCurve::Linear), pt(4.0, b, curve)] };
            evaluate_clip(&c, range, beat)
        };
        let freq = ParamRange::Log { lo: 20.0, hi: 20_000.0 };
        for (beat, hz) in [(0.0, 100.0), (1.0, 200.0), (2.0, 400.0), (3.0, 800.0), (4.0, 1600.0)] {
            assert!((at(freq, (100.0, 1600.0), AutomationCurve::Linear, beat) - hz).abs() < 1e-9, "{beat} 拍");
            assert!((at(freq, (1600.0, 100.0), AutomationCurve::Linear, 4.0 - beat) - hz).abs() < 1e-9, "下り {beat} 拍");
        }
        // OFF (0) からは、目盛の左端の帯を抜けてから上がる。
        let with_off = ParamRange::LogWithOff { lo: 20.0, hi: 2_000.0 };
        assert_eq!(at(with_off, (0.0, 2_000.0), AutomationCurve::Linear, 0.04), 0.0);
        assert!((at(with_off, (0.0, 2_000.0), AutomationCurve::Linear, 2.0) - with_off.from_norm(0.5)).abs() < 1e-9);
        assert!((at(ParamRange::Quadratic { hi: 5.0 }, (0.0, 5.0), AutomationCurve::Linear, 2.0) - 1.25).abs() < 1e-12);
        // 目盛の外の値 (画面の外に置いた字幕) も、丸めずにつなぐ。
        assert_eq!(at(UNIT, (-1.0, 3.0), AutomationCurve::Linear, 2.0), 1.0);
        // 曲げた区間は、上りでも下りでも同じ高さの割合を通る。
        let bent = AutomationCurve::Arc { bend: 3.0 };
        let w = crate::curve::arc(0.25, 3.0);
        assert!((at(UNIT, (0.2, 0.8), bent, 1.0) - (0.2 + 0.6 * w)).abs() < 1e-12);
        assert!((at(freq, (1600.0, 100.0), bent, 1.0) - 1600.0 * 0.0625f64.powf(w)).abs() < 1e-9);
        assert!((at(UNIT, (0.0, 1.0), AutomationCurve::SCurve { bend: 5.0 }, 2.0) - 0.5).abs() < 1e-12);
    }

    /// 曲がった線の上に点を足しても、線の途中で切り出しても、鳴る値は変わらない。足した点を消せば、元の 1 区間に戻る。
    #[test]
    fn cutting_a_curved_segment_keeps_its_shape() {
        let freq = ParamRange::Log { lo: 20.0, hi: 20_000.0 };
        let shapes = [
            AutomationCurve::Hold,
            AutomationCurve::Linear,
            AutomationCurve::Arc { bend: 4.0 },
            AutomationCurve::Arc { bend: -30.0 },
            AutomationCurve::SCurve { bend: 3.0 },
            AutomationCurve::SCurve { bend: -8.0 },
        ];
        for (range, a, b) in [(UNIT, 0.9, 0.1), (freq, 40.0, 15_000.0), (ParamRange::steps(6), 5.0, 0.0)] {
            for curve in shapes {
                let whole = AutomationContent {
                    next_point_id: 3,
                    points: vec![pt(0.1, a, AutomationCurve::Linear), pt(4.1, b, curve)],
                };
                let norm_at = |c: &AutomationContent, beat: f64| range.to_norm(evaluate_clip(c, range, beat));
                for cut in [0.6, 2.1, 3.2] {
                    let mut with_point = whole.clone();
                    let at = add_point_on_line(&mut with_point, range, cut);
                    assert_eq!(with_point.points[at].time_beat, cut);
                    let window = curve_in_window(&whole, range, cut, 3.6);
                    assert_eq!((window[0].time_beat, window[window.len() - 1].time_beat), (0.0, 3.6 - cut));
                    let window = AutomationContent { next_point_id: 0, points: window };
                    let mut removed = with_point.clone();
                    removed.remove_point(at);
                    // S 字は、真ん中にも点が足されている。
                    if removed.points.len() > 2 {
                        removed.remove_point(1);
                    }
                    for i in 0..90 {
                        let beat = f64::from(i) / 20.0;
                        let want = norm_at(&whole, beat);
                        for (what, line) in [("割る", &with_point), ("割った点を消す", &removed)] {
                            let off = (norm_at(line, beat) - want).abs();
                            assert!(off < 1e-6, "{curve:?} を {cut} 拍で{what}と {beat} 拍で {off} ずれる");
                        }
                        if (cut..3.6).contains(&beat) {
                            let off = (norm_at(&window, beat - cut) - want).abs();
                            assert!(off < 1e-6, "{curve:?} の {cut} 拍からの窓が {beat} 拍で {off} ずれる");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn lane_value_falls_back_to_default_when_disabled() {
        let lane = AutomationLane {
            id: 1,
            enabled: false,
            default_value: 0.7,
            ..AutomationLane::new(
                AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                0.7,
            )
        };
        let store: HashMap<ContentId, ClipContent> = HashMap::new();
        assert!((lane_value_at(&lane, &store, 1.0) - 0.7).abs() < 1e-9);
    }

    #[test]
    fn lane_value_falls_back_to_default_in_clip_gaps() {
        let lane = AutomationLane {
            id: 1,
            default_value: 0.3,
            clips: vec![],
            ..AutomationLane::new(
                AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                0.3,
            )
        };
        let store: HashMap<ContentId, ClipContent> = HashMap::new();
        assert!((lane_value_at(&lane, &store, 5.0) - 0.3).abs() < 1e-9);
    }

    #[test]
    fn lane_value_evaluates_clip_when_inside_range() {
        let cid: ContentId = 42;
        let mut store: HashMap<ContentId, ClipContent> = HashMap::new();
        store.insert(
            cid,
            ClipContent::Automation(AutomationContent {
                next_point_id: 0,
                points: vec![
                    pt(0.0, 0.0, AutomationCurve::Linear),
                    pt(4.0, 1.0, AutomationCurve::Linear),
                ],
            }),
        );
        let lane = AutomationLane {
            id: 1,
            default_value: 0.0,
            clips: vec![AutomationClip {
                id: 1,
                name: "auto1".into(),
                start_beat: 8.0,
                length_beats: 4.0,
                content_id: cid,
                content_offset_beats: 0.0,
                color: None,
            }],
            next_clip_id: 2,
            ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan), 0.0)
        };
        // At song_beat = 10.0 (= clip-local 2.0) → 0.5.
        assert!((lane_value_at(&lane, &store, 10.0) - 0.5).abs() < 1e-9);
        // Outside the clip range falls back to default.
        assert!((lane_value_at(&lane, &store, 7.99) - 0.0).abs() < 1e-9);
        assert!((lane_value_at(&lane, &store, 12.0) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn wrong_variant_falls_back_to_default() {
        // Defensive: if a content_id resolves to a Midi/Audio variant,
        // we treat the lane as if no clip covered the beat.
        let cid: ContentId = 7;
        let mut store: HashMap<ContentId, ClipContent> = HashMap::new();
        store.insert(cid, ClipContent::Midi(crate::model::MidiContent::default()));
        let lane = AutomationLane {
            id: 1,
            default_value: 0.42,
            clips: vec![AutomationClip {
                id: 1,
                name: "stale".into(),
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cid,
                content_offset_beats: 0.0,
                color: None,
            }],
            ..AutomationLane::new(
                AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                0.42,
            )
        };
        assert!((lane_value_at(&lane, &store, 1.0) - 0.42).abs() < 1e-9);
    }

    /// 全 `AutomationTarget` (NativeParam は 4 種の全住所、MasterLimiter を含む)。variant を足したら
    /// `cover` の網羅 match が落ちるので、ここへの追加を忘れない。
    fn every_target() -> Vec<AutomationTarget> {
        use crate::model::{
            GroupTransformParam as G, ImageBuiltinParam as I, MasterLimiterParam, NativeKind, NativeParamId,
            SplitEdge, TextBuiltinParam as X,
        };
        fn cover(t: &AutomationTarget) {
            match t {
                AutomationTarget::TrackBuiltin(_)
                | AutomationTarget::PluginParam { .. }
                | AutomationTarget::NativeParam { .. }
                | AutomationTarget::MasterLimiter(_)
                | AutomationTarget::SongTempo
                | AutomationTarget::SongTimeSigNumerator
                | AutomationTarget::SongTranspose
                | AutomationTarget::ImageBuiltin(_)
                | AutomationTarget::TextBuiltin(_)
                | AutomationTarget::GroupTransform(_)
                | AutomationTarget::ModSourceParam { .. }
                | AutomationTarget::ModRoutingDepth { .. } => {}
            }
        }
        use TrackBuiltinParam as B;
        let mut v: Vec<AutomationTarget> = [
            B::Volume,
            B::Pan,
            B::Mute,
            B::SendGain { send_id: 1, legacy_send_idx: None },
            B::ChainGain { chain_id: 1 },
            B::ChainPan { chain_id: 1 },
            B::ParallelOutGain { parallel_id: 1 },
            B::ParallelSplitFreq { parallel_id: 1, edge: SplitEdge::LowMid },
            B::ParallelSplitFreq { parallel_id: 1, edge: SplitEdge::MidHigh },
            B::ParallelSelect { parallel_id: 1 },
            B::DeviceMix { device_id: 1 },
        ]
        .into_iter()
        .map(AutomationTarget::TrackBuiltin)
        .collect();
        v.push(AutomationTarget::PluginParam { device_id: 1, param_id: 2, legacy_device_index: None });
        for kind in NativeKind::ALL {
            v.extend(NativeParamId::all_of(kind).iter().map(|&param| AutomationTarget::NativeParam { device_id: 1, param }));
        }
        v.extend([MasterLimiterParam::On, MasterLimiterParam::Ceiling].map(AutomationTarget::MasterLimiter));
        v.extend([AutomationTarget::SongTempo, AutomationTarget::SongTimeSigNumerator, AutomationTarget::SongTranspose]);
        v.extend([I::X, I::Y, I::W, I::H, I::Opacity, I::Rotation].map(AutomationTarget::ImageBuiltin));
        v.extend(
            [
                X::X, X::Y, X::W, X::H, X::Opacity, X::Rotation, X::FontSize, X::FillR, X::FillG, X::FillB,
                X::FillA, X::OutlineR, X::OutlineG, X::OutlineB, X::OutlineA, X::OutlineWidth, X::ShadowR,
                X::ShadowG, X::ShadowB, X::ShadowA, X::ShadowOffsetX, X::ShadowOffsetY, X::ShadowBlur,
            ]
            .map(AutomationTarget::TextBuiltin),
        );
        v.extend(
            [G::X, G::Y, G::Rotation, G::ScaleX, G::ScaleY, G::AnchorX, G::AnchorY, G::Opacity]
                .map(AutomationTarget::GroupTransform),
        );
        v.extend(ModParam::ALL.map(|param| AutomationTarget::ModSourceParam { source_id: 1, param }));
        v.push(AutomationTarget::ModRoutingDepth { routing_id: 1 });
        v.iter().for_each(cover);
        v
    }

    /// 全 target の目盛 ([`target_range`]) で、norm は plain に対して単調非減少。オン / オフ以外は、点の間を直線で
    /// 結んだ値が画面でも直線に乗る (norm で等間隔に進む)。
    #[test]
    fn target_range_is_consistent_for_every_target() {
        let targets = every_target();
        assert!(targets.len() > 90, "列挙が欠けている: {}", targets.len());
        for t in &targets {
            let r = target_range(t, None);
            let (lo, hi) = r.display_range();
            let plains: Vec<f64> = (0..=20).map(|i| lo + (hi - lo) * f64::from(i) / 20.0).collect();
            let norms: Vec<f64> = plains.iter().map(|&p| r.to_norm(p)).collect();
            assert!(norms.windows(2).all(|w| w[1] >= w[0] - 1e-12), "{t:?}: norm が単調でない {norms:?}");
            if matches!(r, ParamRange::Toggle) {
                continue;
            }
            for (a, b) in [(0.1, 0.9), (0.7, 0.2)] {
                for w in [0.0, 0.3, 0.5, 1.0] {
                    let on_screen = r.to_norm(r.between(r.from_norm(a), r.from_norm(b), w));
                    assert!((on_screen - (a + (b - a) * w)).abs() < 1e-9, "{t:?}: {a}→{b} の {w} で {on_screen}");
                }
            }
        }
        // 段は番号で載る (3 段の真ん中 = 半分の高さ)。
        let ratio = AutomationTarget::NativeParam {
            device_id: 1,
            param: crate::model::NativeParamId::BusComp(crate::model::BusCompParam::Ratio),
        };
        assert!((plain_to_norm(&ratio, 1.0) - 0.5).abs() < 1e-6);
    }

    /// `plain_to_norm_ranged` は末尾で `clamp(0, 1)` するので、**目盛の外の値は端に飽和して norm から復元できない**。
    /// 点の間の値は、norm ではなく [`ParamRange::between`] で補間する (目盛の外へも続く)。
    #[test]
    fn plain_to_norm_saturates_outside_the_window() {
        let t = AutomationTarget::GroupTransform(crate::model::GroupTransformParam::AnchorX);
        // 窓の内側は恒等 (往復する)。
        let inside = plain_to_norm_ranged(&t, 0.25, None);
        assert!((f64::from(inside) - 0.25).abs() < 1e-6);
        assert!((norm_to_plain_ranged(&t, inside, None) - 0.25).abs() < 1e-6);
        // 窓の外は端に飽和し、 逆写像が元に戻らない。
        let below = plain_to_norm_ranged(&t, -0.5, None);
        assert!((below - 0.0).abs() < 1e-6, "下端に飽和: got {below}");
        assert!(
            (norm_to_plain_ranged(&t, below, None) - (-0.5)).abs() > 0.4,
            "飽和した norm から plain は復元できない"
        );
        let above = plain_to_norm_ranged(&t, 1.5, None);
        assert!((above - 1.0).abs() < 1e-6, "上端に飽和: got {above}");
        assert!(
            (norm_to_plain_ranged(&t, above, None) - 1.5).abs() > 0.4,
            "飽和した norm から plain は復元できない"
        );
    }

    // ---- Phase 5 Step 5.2: evaluate_song_tempo tests ----

    /// Phase 5 Step 5.2: helper を build する Song fixture。 base bpm 120、
    /// SongTempo lane (curve 60..240) を持たせる。 single SongTempo lane
    /// (= Bitwig も typical に 1 lane) を assumption。
    fn song_with_tempo_curve(
        start_value: f64,
        end_value: f64,
        clip_length: f64,
    ) -> crate::model::Song {
        use crate::model::{
            AutomationClip, AutomationContent, AutomationLane, AutomationPoint,
            AutomationTarget, ClipContent, Song,
        };
        let mut song = Song {
            bpm: 120.0,
            ..Song::default()
        };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Automation(AutomationContent {
                next_point_id: 0,
                points: vec![
                    AutomationPoint {
                        id: 0,
                        time_beat: 0.0,
                        value: start_value,
                        curve: AutomationCurve::Linear,
                    },
                    AutomationPoint {
                        id: 0,
                        time_beat: clip_length,
                        value: end_value,
                        curve: AutomationCurve::Linear,
                    },
                ],
            }),
        );
        let lane_id = song.alloc_song_lane_id();
        let mut lane = AutomationLane::new(AutomationTarget::SongTempo, 120.0);
        lane.id = lane_id;
        lane.clips.push(AutomationClip {
            id: 1,
            name: "Tempo".into(),
            start_beat: 0.0,
            length_beats: clip_length,
            content_id: cid,
            content_offset_beats: 0.0,
            color: None,
        });
        lane.next_clip_id = 2;
        song.song_lanes.push(lane);
        song
    }

    /// SongTempo lane が無い場合は `song.bpm` を返す (= constant fallback)。
    #[test]
    fn evaluate_song_tempo_falls_back_to_song_bpm_when_no_lane() {
        let song = crate::model::Song {
            bpm: 140.0,
            ..crate::model::Song::default()
        };
        assert_eq!(evaluate_song_tempo(&song, 0.0), 140.0);
        assert_eq!(evaluate_song_tempo(&song, 100.0), 140.0);
    }

    /// SongTempo lane が disabled の場合も song.bpm にフォールバック。
    #[test]
    fn evaluate_song_tempo_disabled_lane_falls_back() {
        let mut song = song_with_tempo_curve(80.0, 160.0, 4.0);
        song.song_lanes[0].enabled = false;
        // curve 評価で beat=2 なら 120.0 になるはずだが、 disabled で 120.0
        // (= song.bpm = base) に戻る。 たまたま同値なので分かりにくいが、
        // base を変えて確認。
        song.bpm = 90.0;
        assert!((evaluate_song_tempo(&song, 2.0) - 90.0).abs() < 1e-6);
    }

    /// SongTempo curve の midpoint 評価 (= linear で 60→180 なら beat 2 で 120)。
    #[test]
    fn evaluate_song_tempo_linear_midpoint() {
        let song = song_with_tempo_curve(60.0, 180.0, 4.0);
        let v = evaluate_song_tempo(&song, 2.0);
        assert!((v - 120.0).abs() < 0.01, "expected ~120 at beat 2, got {v}");
    }

    /// constant bpm では beats↔samples は線形で round-trip する (export が
    /// tempo 無し曲で従来挙動と一致することの保証)。
    #[test]
    fn beats_to_samples_constant_bpm_is_linear_and_round_trips() {
        let song = crate::model::Song { bpm: 120.0, ..crate::model::Song::default() };
        // 4 beats @ 120 bpm @ 48k = 4 * 0.5s * 48000 = 96000 samples。
        assert_eq!(beats_to_samples(&song, 48000, 4.0), 96000);
        assert_eq!(beats_to_samples(&song, 48000, 0.0), 0);
        let b = samples_to_beats(&song, 48000, 96000);
        assert!((b - 4.0).abs() < 1e-2, "round-trip beat got {b}");
    }

    /// tempo ramp を持つ曲は積分された (= 平均テンポが遅いほど長い) sample 数になる。
    /// 60→180 bpm linear over 4 beats: ∫ 60/bpm(b) db = 2 ln 3 秒 ≈ 2.1972s。
    /// @48k ≈ 105466 samples で、 constant-120 推定 (96000) を上回る (= 旧 export が
    /// 曲を早切りしていたぶん)。 これが A2「export がテンポオートメーションを焼く」の核。
    #[test]
    fn beats_to_samples_integrates_tempo_ramp() {
        let song = song_with_tempo_curve(60.0, 180.0, 4.0);
        let s = beats_to_samples(&song, 48000, 4.0);
        let analytic = (2.0 * 3.0_f64.ln() * 48000.0).round() as i64; // ≈ 105466
        assert!(
            (s as i64 - analytic).abs() < 300,
            "integrated {s} vs analytic {analytic}"
        );
        assert!(s > 96_000, "ramp should exceed constant-120 estimate, got {s}");
        let b = samples_to_beats(&song, 48000, s);
        assert!((b - 4.0).abs() < 0.05, "round-trip beat got {b}");
    }

    /// curve 範囲外 (= clip 外) は `lane.default_value` = 120.0 を返す。
    #[test]
    fn evaluate_song_tempo_out_of_clip_returns_default() {
        let song = song_with_tempo_curve(60.0, 180.0, 4.0);
        // beat = 10 は clip [0, 4) の外。 default_value (= 120.0) が返る。
        let v = evaluate_song_tempo(&song, 10.0);
        assert!((v - 120.0).abs() < 0.01, "expected default 120, got {v}");
    }

    /// 上限 clamp: SongTempo curve の値が異常に大きい場合 1000 BPM で clamp。
    #[test]
    fn evaluate_song_tempo_clamps_high() {
        let song = song_with_tempo_curve(5000.0, 5000.0, 4.0);
        let v = evaluate_song_tempo(&song, 2.0);
        assert!((v - 1000.0).abs() < 1e-6, "expected clamp to 1000, got {v}");
    }

    /// 下限 clamp: SongTempo curve の値が 1 BPM 未満なら 1 で clamp
    /// (= divide by zero リスク回避)。
    #[test]
    fn evaluate_song_tempo_clamps_low() {
        let song = song_with_tempo_curve(0.0, 0.0, 4.0);
        let v = evaluate_song_tempo(&song, 2.0);
        assert!((v - 1.0).abs() < 1e-6, "expected clamp to 1, got {v}");
    }

    /// テンポも、線の形のとおりに変わる。
    #[test]
    fn evaluate_song_tempo_follows_a_bent_line() {
        use crate::model::{
            AutomationClip, AutomationContent, AutomationLane, AutomationPoint,
            AutomationTarget, ClipContent, Song,
        };
        let mut song = Song {
            bpm: 120.0,
            ..Song::default()
        };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Automation(AutomationContent {
                next_point_id: 0,
                points: vec![
                    AutomationPoint {
                        id: 0,
                        time_beat: 0.0,
                        value: 60.0,
                        curve: AutomationCurve::Linear,
                    },
                    AutomationPoint {
                        id: 0,
                        time_beat: 4.0,
                        value: 180.0,
                        curve: AutomationCurve::SCurve { bend: 0.8 },
                    },
                ],
            }),
        );
        let lane_id = song.alloc_song_lane_id();
        let mut lane = AutomationLane::new(AutomationTarget::SongTempo, 120.0);
        lane.id = lane_id;
        lane.clips.push(AutomationClip {
            id: 1,
            name: "Tempo".into(),
            start_beat: 0.0,
            length_beats: 4.0,
            content_id: cid,
            content_offset_beats: 0.0,
            color: None,
        });
        lane.next_clip_id = 2;
        song.song_lanes.push(lane);

        // beat=0 は始点 (= 60)、 beat=2 は中央 (60..180 範囲内)、 beat=3 は
        // 終端近傍 (= clip 内で 180 に近い)。 clip 末端 beat=4 は半開区間
        // `[0, 4)` で clip 外扱いなので、 evaluate_song_tempo は
        // `lane.default_value = 120.0` を返す (= eval を確認するなら範囲内
        // beat を使う)。
        let v_start = evaluate_song_tempo(&song, 0.0);
        let v_mid = evaluate_song_tempo(&song, 2.0);
        let v_near_end = evaluate_song_tempo(&song, 3.9);
        assert!((v_start - 60.0).abs() < 0.1, "start = 60, got {v_start}");
        assert!(
            v_mid > 60.0 && v_mid < 180.0,
            "mid in (60, 180), got {v_mid}"
        );
        assert!(
            v_near_end > 150.0 && v_near_end < 180.0,
            "near_end in (150, 180), got {v_near_end}"
        );
    }

    #[test]
    fn apply_modulation_adds_unipolar() {
        use crate::model::{AutomationTarget, ModRouting, Polarity, TrackBuiltinParam};
        // docs/plan_modulation_routing_redesign.md §3: base (1.0) + a unipolar
        // routing keyed by target. No matching routing → base unchanged; scalar
        // 0 → base; scalar 1.0 raises the value.
        let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
        let base = 1.0_f64;
        // No routings → base regardless of scalars.
        assert_eq!(apply_modulation(&target, base, &[], |_| Some(0.5)), base);
        let routings = vec![ModRouting {
            id: 1,
            target: target.clone(),
            source_id: 5,
            depth: 0.5,
            polarity: Polarity::Unipolar,
            enabled: true,
        }];
        assert_eq!(
            apply_modulation(&target, base, &routings, |_| Some(0.0)),
            base,
            "scalar 0 → base (no modulation)"
        );
        let v_full = apply_modulation(&target, base, &routings, |sid| Some(if sid == 5 { 1.0 } else { 0.0 }));
        assert!(
            v_full > base,
            "unipolar depth 0.5 at scalar 1.0 must raise above base ({base} vs {v_full})"
        );
        // A routing whose target doesn't match is ignored.
        let other = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan);
        assert_eq!(
            apply_modulation(&other, 0.0, &routings, |_| Some(1.0)),
            0.0,
            "non-matching target → base unchanged"
        );
        // offset_norm exposes the raw normalized offset.
        let off = modulation_offset_norm(&target, &routings, |_| Some(1.0));
        assert!((off - 0.5).abs() < 1e-6, "unipolar depth 0.5 at s=1 → 0.5, got {off}");
    }

    /// r.md #115: バイパスは **飛ばす** (0 を足すのではない)。 `enabled == false` の routing と、
    /// 面に無い source (`scalar` が `None`) の routing は、 Bipolar でも offset に寄与しない。
    #[test]
    fn bypassed_routing_and_absent_source_are_skipped_even_when_bipolar() {
        use crate::model::{AutomationTarget, ModRouting, Polarity, TrackBuiltinParam};
        let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan);
        let mk = |id: u32, source_id: u32, enabled: bool| ModRouting {
            id,
            target: target.clone(),
            source_id,
            depth: 0.5,
            polarity: Polarity::Bipolar,
            enabled,
        };
        // 有効な Bipolar は scalar 0 で -depth。
        let live = vec![mk(1, 5, true)];
        assert!((modulation_offset_norm(&target, &live, |_| Some(0.0)) + 0.5).abs() < 1e-6);
        // routing バイパス → 0。
        let bypassed = vec![mk(1, 5, false)];
        assert_eq!(modulation_offset_norm(&target, &bypassed, |_| Some(0.0)), 0.0);
        assert_eq!(apply_modulation(&target, 0.25, &bypassed, |_| Some(0.0)), 0.25, "base のまま");
        // source が面に無い (= バイパス中) → 0。 他の有効な routing は生きる。
        let mixed = vec![mk(1, 5, true), mk(2, 6, true)];
        let off = modulation_offset_norm(&target, &mixed, |sid| (sid == 6).then_some(1.0));
        assert!((off - 0.5).abs() < 1e-6, "source 6 だけ (+0.5)、 source 5 は飛ばす: {off}");
    }
}
