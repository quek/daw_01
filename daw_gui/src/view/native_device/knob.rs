//! 内蔵 device のつまみ (+ 数値欄)。Rack Par / Mixer 帯 / マスターパネルが同じ関数を呼ぶ (§10.4)。
//!
//! 旧 `strip_sections::strip_knob` と `master_strip_ui::master_knob` を 1 本にしたもの。値の住所は
//! オートメーション / 変調の target (`NativeParam{device_id, param}` / `MasterLimiter(Ceiling)`) と
//! 同じなので (内蔵シンセは `PluginParam`)、ノブ専用の値配管を作らず既存の口をそのまま通す:
//!
//! | 役割 | 口 |
//! |---|---|
//! | 正規化 | `common::automation::{plain_to_norm_ranged, norm_to_plain_ranged}` |
//! | 表示値 (再生中はレーン値) | `AppData::live_native_param` / `live_lane_value` |
//! | 変調の帯と深さドラッグ | `view::modulation::build_mod` / `push_mod_depth_bracket` |
//! | undo 1 step + 録音 | `view::param_gesture::push_param_gesture` (1 面・1 param につき 1 回) |
//! | 数値の書式と値域 | `AppData::value_display` / `automation_value_display` |
//! | 編集 (自動 ON + 値 IPC) | `DeviceEvent::NativeEdit` / `MasterLimiterEdit` / `SetPluginParam` |

use std::hash::Hash;

use common::automation::{norm_to_plain_ranged, plain_to_norm, plain_to_norm_ranged};
use common::model::{
    AutomationTarget, BusCompParam, EqParam, MasterLimiterParam, NativeDevice, NativeParamId,
    RackPanelKey,
};
use daw_ui_core::widgets::knob::KNOB_UNITS_PER_PX;
use daw_ui_core::{Edit, KnobStyle, ScrubCurve, ScrubableNumberStyle, Ui};
use daw_ui_renderer::{Color, Rect, RectCommand};

use super::{ParamOwner, wid};
use crate::app::{AppData, AppEvent, ModControlDomain, ParamSurface, PluginParamRow};
use crate::automation_value::{AutomationValueDisplay, automation_value_display};
use crate::event_device::DeviceEvent;
use crate::event_native::{MasterLimiterEdit, NativeEdit};
use crate::handler::view_model::LiveParamScope;
use crate::view::modulation::{build_mod, push_mod_depth_bracket};
use crate::view::param_gesture::push_param_gesture;

/// 数値欄の font size (Q12 の Par の格子 = 52×16 に合わせる)。
const VALUE_FONT: f32 = 10.0;
/// 数値欄の左余白 (52px 幅に `-12.5 dB` が収まる詰め方)。
const VALUE_PAD_X: f32 = 2.0;
/// 効かない (dimmed) つまみ / 数値欄 / 選択欄に被せる面の色の不透明度。効くものの隣に並ぶので、はっきり薄くする。
pub(crate) const DIM_ALPHA: f32 = 0.55;

/// [`native_knob`] / [`native_knob_with_value`] の引数。
pub struct NativeKnobSpec<'a> {
    /// どの面が描くか (widget id とジェスチャー所有者の鍵)。
    pub surface: ParamSurface,
    /// lane / routing の持ち主 (device を持つトラック、master chain なら master)。
    pub owner: ParamOwner<'a>,
    /// 描画時点の device (`Song` の値)。表示値は `owner` のレーンを重ねて決める。
    pub device: &'a NativeDevice,
    /// `device` の種類に実在する住所。`On` / 種類違い / 実在しない組は何も描かない。
    pub param: NativeParamId,
    /// つまみの矩形。
    pub rect: Rect,
    /// つまみが載っている面の色 (可動範囲外のリングをくり抜く色、沈めるときの色)。
    pub surface_bg: Color,
    /// 回しても今は音が変わらないつまみ (`CompMode::overrides` / OFF のフィルタバンド)。
    pub dimmed: bool,
    /// 同じ面で同じ param を動かす別 widget (カーブ点 / ホイール Q) のドラッグ状態。
    /// ジェスチャーはつまみ・数値欄・これの OR で 1 本にする。
    pub external_drag: bool,
    /// フレームで 1 回だけ組む live 値の文脈。
    pub scope: &'a LiveParamScope,
}

/// つまみ 1 個 (+ 数値欄) の結果。
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeKnobResponse {
    /// つまみか数値欄の上にカーソルがある。
    pub hovered: bool,
    /// つまみか数値欄をドラッグ中 (`external_drag` は含まない)。
    pub dragging: bool,
    /// いま描いた値 (plain)。ドラッグ中は widget の preview (model より 1 フレーム先行)。
    /// hover 読み出し (`"Thr -12.0dB"`) はこれを `automation_value_display` で書式化する。
    pub displayed_plain: f64,
}

/// 内蔵 device のつまみ (数値欄なし。Mixer 帯 / マスターパネル)。
pub fn native_knob(app: &AppData, ui: &mut Ui<'_, AppData>, spec: &NativeKnobSpec<'_>) -> NativeKnobResponse {
    match native_core(app, spec) {
        Some(core) => draw_param_knob(app, ui, core, None),
        None => NativeKnobResponse::default(),
    }
}

/// つまみ + その下の数値欄 (Q12: 数値は常に出る。ドラッグで変更 / クリックで数値入力 /
/// ダブルクリックで既定値)。ジェスチャーはつまみと数値欄で 1 本。
pub fn native_knob_with_value(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    spec: &NativeKnobSpec<'_>,
    value_rect: Rect,
) -> NativeKnobResponse {
    match native_core(app, spec) {
        Some(core) => draw_param_knob(app, ui, core, Some(value_rect)),
        None => NativeKnobResponse::default(),
    }
}

/// master のフェーダー後 Limiter の Ceiling つまみ (`value_rect` が `Some` なら数値欄も)。
pub fn limiter_knob(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    surface: ParamSurface,
    rect: Rect,
    surface_bg: Color,
    scope: &LiveParamScope,
    value_rect: Option<Rect>,
) -> NativeKnobResponse {
    let song = app.cur.song_doc.song();
    let param = MasterLimiterParam::Ceiling;
    let target = AutomationTarget::MasterLimiter(param);
    let plain = app.live_lane_value(scope, ParamOwner::master(song), &target, song.master_limiter.param(param));
    let core = KnobCore {
        surface,
        owner: ParamOwner::master(song),
        panel: RackPanelKey::MasterLimiter,
        key: param,
        range: None,
        display: automation_value_display(&target, None),
        style: native_style(&target),
        target,
        plain,
        default_plain: param.default_plain(),
        rect,
        surface_bg,
        dimmed: false,
        external_drag: false,
        event: move |v| AppEvent::Device(DeviceEvent::MasterLimiterEdit(MasterLimiterEdit::Ceiling(v))),
    };
    draw_param_knob(app, ui, core, value_rect)
}

/// 内蔵シンセ (`PluginInstance::song_owns_param_values`) のつまみ + 数値欄の引数。
pub struct PluginKnobSpec<'a> {
    pub surface: ParamSurface,
    pub owner: ParamOwner<'a>,
    pub device_id: u64,
    pub param: &'a PluginParamRow,
    /// 表示する値 (実値、live)。
    pub plain: f32,
    pub rect: Rect,
    pub value_rect: Rect,
    pub surface_bg: Color,
    /// 同じ面で同じ param を動かす別 widget のドラッグ状態 ([`NativeKnobSpec::external_drag`])。
    pub external_drag: bool,
}

/// 内蔵シンセのつまみ + 数値欄。値の書き方・変調・録音・undo は内蔵 device と同じ 1 本を通る。
pub fn plugin_knob_with_value(app: &AppData, ui: &mut Ui<'_, AppData>, spec: &PluginKnobSpec<'_>) {
    let (device_id, param_id) = (spec.device_id, spec.param.id);
    let target = AutomationTarget::PluginParam { device_id, param_id, legacy_device_index: None };
    let range = Some((spec.param.min, spec.param.max));
    // 正負に振れる値は 0 から左右へ伸ばす。吸着先は既定値なので、既定値が 0 のときだけ吸着させる。
    let style = if spec.param.min < 0.0 {
        KnobStyle {
            arc_origin: plain_to_norm_ranged(&target, 0.0, range),
            detent: spec.param.default_real == 0.0,
            ..KnobStyle::BIPOLAR
        }
    } else {
        KnobStyle::UNIPOLAR
    };
    let core = KnobCore {
        surface: spec.surface,
        owner: spec.owner,
        panel: RackPanelKey::Device(device_id),
        key: param_id,
        display: app.value_display(&target),
        target,
        range,
        style,
        plain: spec.plain,
        default_plain: spec.param.default_real as f32,
        rect: spec.rect,
        surface_bg: spec.surface_bg,
        dimmed: false,
        external_drag: spec.external_drag,
        event: move |v| plugin_param_event(device_id, param_id, v),
    };
    draw_param_knob(app, ui, core, Some(spec.value_rect));
}

/// 内蔵シンセの値の書き込み (実値)。
pub fn plugin_param_event(device_id: u64, param_id: u32, value: f32) -> AppEvent {
    AppEvent::Device(DeviceEvent::SetPluginParam { device_id, param_id, value_real: f64::from(value) })
}

/// つまみ 1 個分の解決済みの記述 (native / Limiter / 内蔵シンセで共有する)。
struct KnobCore<'a, K, E> {
    surface: ParamSurface,
    /// lane / routing の持ち主 (解決済み。変調の帯もこれから引き、つまみごとに木を引き直さない)。
    owner: ParamOwner<'a>,
    panel: RackPanelKey,
    /// widget id の部品内の鍵 (`NativeParamId` / `MasterLimiterParam`)。
    key: K,
    target: AutomationTarget,
    /// `PluginParam` の実 min/max (それ以外の target は `None`)。
    range: Option<(f64, f64)>,
    display: AutomationValueDisplay,
    /// 値弧の起点と吸着 (面の色は `surface_bg`)。
    style: KnobStyle,
    /// 表示する plain 値 (live)。
    plain: f32,
    default_plain: f32,
    rect: Rect,
    surface_bg: Color,
    dimmed: bool,
    external_drag: bool,
    /// plain 値 → 編集イベント。
    event: E,
}

fn native_core<'a>(
    app: &AppData,
    spec: &NativeKnobSpec<'a>,
) -> Option<KnobCore<'a, NativeParamId, impl Fn(f32) -> AppEvent + Copy + Send + 'static>> {
    let dev = spec.device;
    let param = spec.param;
    // On (値域 Toggle) はつまみにしない。種類違い / 実在しない組 (`Eq{Hp,Gain}` 等) も描かない。
    let default_plain = param.default_plain()?;
    dev.param(param)?;
    let device_id = dev.id;
    let target = AutomationTarget::NativeParam { device_id, param };
    Some(KnobCore {
        surface: spec.surface,
        owner: spec.owner,
        panel: RackPanelKey::Device(device_id),
        key: param,
        range: None,
        display: automation_value_display(&target, None),
        style: native_style(&target),
        target,
        plain: app.live_native_param(spec.scope, spec.owner, dev, param),
        default_plain,
        rect: spec.rect,
        surface_bg: spec.surface_bg,
        dimmed: spec.dimmed,
        external_drag: spec.external_drag,
        event: move |v| AppEvent::Device(DeviceEvent::NativeEdit { device_id, edit: NativeEdit::param(param, v) }),
    })
}

fn draw_param_knob<K, E>(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    core: KnobCore<'_, K, E>,
    value_rect: Option<Rect>,
) -> NativeKnobResponse
where
    K: Hash + Copy,
    E: Fn(f32) -> AppEvent + Copy + Send + 'static,
{
    let target = &core.target;
    let (range, desc) = (core.range, core.display);
    let norm = plain_to_norm_ranged(target, f64::from(core.plain), range);
    let default_norm = plain_to_norm_ranged(target, f64::from(core.default_plain), range);
    let m = build_mod(app, target.clone(), f64::from(norm), ModControlDomain::Norm(range), core.owner);
    let event = core.event;
    // 効かないつまみは、値弧の色も抜く (覆いだけでは、青い弧が残って効くつまみと見分けにくい)。
    let accent = if core.dimmed { Some(app.theme.core.text_dim) } else { core.style.accent };
    let knob = ui.knob_at(
        wid(core.surface, core.panel, "knob", core.key),
        core.rect,
        norm,
        default_norm,
        &KnobStyle { surface: Some(core.surface_bg), accent, ..core.style },
        {
            let target = target.clone();
            move |v| dispatch(event(norm_to_plain_ranged(&target, v, range) as f32))
        },
        Some(m.modulation()),
    );
    if core.dimmed {
        dim(ui, core.rect, core.surface_bg, core.rect.w * 0.5, DIM_ALPHA);
    }
    // つまみの preview は model より 1 フレーム先行する (ドラッグ / ダブルクリック)。動いていなければ
    // 正規化の往復で丸めずに live 値そのものを使う。
    let knob_plain = if (knob.displayed_value - norm).abs() <= f32::EPSILON {
        f64::from(core.plain)
    } else {
        let plain = norm_to_plain_ranged(target, knob.displayed_value, range);
        if desc.whole { plain.round() } else { plain }
    };

    let field = value_rect.map(|r| {
        let resp = ui.scrubable_number_at(
            wid(core.surface, core.panel, "value", core.key),
            r,
            (desc.to_display)(knob_plain),
            (desc.to_display)(f64::from(core.default_plain)),
            desc.format,
            &value_style(app, &desc),
            // 表示レンジの SSoT (`AutomationValueDisplay`) を通してから plain へ落とす。数値入力の確定と
            // ダブルクリックは 1 イベントで完結する (それ自体が 1 undo step)。
            move |v| dispatch(event((desc.from_display)(v.clamp(desc.range.0, desc.range.1)) as f32)),
            None,
            // 変調の帯と深さドラッグはつまみ 1 つに集約する (同じ変調を 2 か所で編集させない)。
            None,
        );
        if core.dimmed {
            dim(ui, r, core.surface_bg, 3.0, DIM_ALPHA);
        }
        resp
    });

    let field_dragging = field.as_ref().is_some_and(|f| f.dragging);
    push_param_gesture(
        ui,
        app,
        core.surface,
        core.owner.id,
        target.clone(),
        knob.dragging || field_dragging || core.external_drag,
    );
    push_mod_depth_bracket(ui, app, core.surface, core.owner.id, target, knob.mod_dragging);

    NativeKnobResponse {
        hovered: knob.hovered || field.as_ref().is_some_and(|f| f.hovered),
        dragging: knob.dragging || field_dragging,
        displayed_plain: field.as_ref().map_or(knob_plain, |f| (desc.from_display)(f.displayed_value)),
    }
}

/// 値弧の起点。0 を中心に振れる値 (EQ Gain / Tone EQ / Bus Comp Makeup / Auto Filter の一部) は 0 から左右へ伸ばして 0 に
/// 吸着させ、それ以外は左端 (7 時) から伸ばす。
fn native_style(target: &AutomationTarget) -> KnobStyle {
    let bipolar = match target {
        AutomationTarget::NativeParam { param, .. } => match param {
            NativeParamId::Eq { param: EqParam::Gain, .. }
            | NativeParamId::ToneEq(_)
            | NativeParamId::BusComp(BusCompParam::Makeup) => true,
            NativeParamId::AutoFilter(p) => p.is_bipolar(),
            _ => false,
        },
        _ => false,
    };
    // 0 dB は値域の中央とは限らない (Bus Comp Makeup は -5..+15 dB で 0.25)。
    if bipolar {
        KnobStyle { arc_origin: plain_to_norm(target, 0.0), ..KnobStyle::BIPOLAR }
    } else {
        KnobStyle::UNIPOLAR
    }
}

/// 数値欄の style。ドラッグの感度はつまみと同じ「値域全体を 250px」に揃える
/// (対数の値域は正規化領域で動かす)。
fn value_style(app: &AppData, display: &AutomationValueDisplay) -> ScrubableNumberStyle {
    let p = &app.theme.core;
    // 目盛に載らない `LogWithOff` の OFF (0) は、つまみと同じく左へ引き切ると出る (書式がラベルで名指しする値)。
    let (curve, (lo, hi)) = display.scrub;
    let sensitivity = match curve {
        ScrubCurve::Log => KNOB_UNITS_PER_PX,
        ScrubCurve::Linear => (hi - lo) as f32 * KNOB_UNITS_PER_PX,
    };
    ScrubableNumberStyle {
        bg_color_hovered: p.control,
        bg_color_dragging: p.scrub_drag_bg,
        font_size: VALUE_FONT,
        pad_x: VALUE_PAD_X,
        sensitivity,
        range: Some((lo, hi)),
        curve,
        whole: display.whole,
        unit: display.unit,
        // ◉ (変調の待受) 中につまみを触ると深さのドラッグになる。数値欄は変調を持たないので、
        // 同じ操作で値そのものが動かないよう読み取り専用にする。
        read_only: app.cur.peph.armed_mod_source.is_some(),
        ..ScrubableNumberStyle::from_palette(p)
    }
}

/// 載っている面の色を半透明に被せて沈める (触れるまま = 触ると自動で ON になる入口として残す)。
pub(crate) fn dim(ui: &mut Ui<'_, AppData>, rect: Rect, surface_bg: Color, radius: f32, alpha: f32) {
    ui.push_rect(RectCommand {
        rect,
        fill: surface_bg.with_alpha(alpha),
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [radius; 4],
        clip_rect: None,
    });
}

fn dispatch(event: AppEvent) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| {
        app.handle_event(event);
    })
}
