//! インスペクタの「ミキサー」の帯: カーソルのトラックの音量 / パン / M・S・R / センド。
//!
//! ミキサーを閉じていても 1 本ぶんの操作がひととおりできるようにする。値・イベント・変調・オートメーションの
//! 記録はミキサーの帯 (`view::mixer_strips`) と同じで、ジェスチャーの所有者だけが違う面 ([`SURFACE`]) になる。
//! マスターは送りもパンも持たないので音量だけ。
//!
//! widget の id はトラック id / センド id で作る — 選択を変えたり上のセンドを消したりしても、ドラッグや入力中の
//! 状態が別の行へ移らない。

use common::model::{AutomationTarget, MASTER_TRACK_ID, Send, SendMode, Track, TrackBuiltinParam};
use daw_ui_core::{
    Edit, LevelMeterStyle, MeterBallistic, MeterScale, Modulation, ScrubableNumberFormat, ScrubableNumberStyle,
    SliderStyle, Ui, slider_track,
};
use daw_ui_renderer::Rect;

use super::band::sub_heading;
use super::form::{self, FormCols};
use super::layout::{FORM_GAP, FORM_ROW_H, FORM_ROW_PITCH, MIX_METER_H, MIX_MUTE_W, MIX_NUM_W, MIX_PREPOST_W};
use super::vocab;
use crate::app::{AppData, AppEvent, ParamSurface, ScrubGesture};
use crate::app_types::ModControlDomain;
use crate::automation_value::{AutomationValueDisplay, automation_value_display};
use crate::handler::view_model::LiveParamScope;
use crate::view::mixer_strips::{style_armed, style_mute, style_send_mute, style_send_prepost, style_solo};
use crate::view::modulation::{ModBuild, build_mod, push_mod_depth_bracket};
use crate::view::native_device::ParamOwner;
use crate::view::param_gesture::push_param_gesture;
use crate::view::scrub_gesture;

const SURFACE: ParamSurface = ParamSurface::Rack;

/// 値の欄を割った列。
struct MixCols {
    form: FormCols,
    slider_w: f32,
}

impl MixCols {
    fn new(form: FormCols) -> Self {
        let tail = MIX_NUM_W + MIX_PREPOST_W + MIX_MUTE_W + FORM_GAP * 3.0;
        Self { slider_w: (form.value_w - tail).max(1.0), form }
    }

    fn slider(&self, y: f32) -> Rect {
        Rect { w: self.slider_w, ..self.form.value(y) }
    }

    fn number(&self, y: f32) -> Rect {
        Rect { x: self.form.value_x + self.slider_w + FORM_GAP, y, w: MIX_NUM_W, h: FORM_ROW_H }
    }

    fn prepost(&self, y: f32) -> Rect {
        Rect { x: self.number(y).x + MIX_NUM_W + FORM_GAP, y, w: MIX_PREPOST_W, h: FORM_ROW_H }
    }

    fn mute(&self, y: f32) -> Rect {
        Rect { x: self.prepost(y).x + MIX_PREPOST_W + FORM_GAP, y, w: MIX_MUTE_W, h: FORM_ROW_H }
    }
}

/// 帯の中身。返り値 = 次の行の y。
pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect, pad: f32, y: f32, track_id: u32) -> f32 {
    let c = MixCols::new(form::cols(area.x + pad, area.w - pad * 2.0));
    if track_id == MASTER_TRACK_ID {
        return draw_master(app, ui, &c, y);
    }
    let song = app.cur.song_doc.song();
    let Some(index) = song.track_index_by_id(track_id) else {
        return y;
    };
    let track = &song.tracks[index];
    // 再生中のレーンの値に追従する (ミキサーと同じ口)。
    let scope = app.live_param_scope();
    let y = draw_volume(app, ui, &c, y, track, &scope);
    let y = draw_meter(app, ui, &c, y, track_id, index);
    let y = draw_pan(app, ui, &c, y, track, &scope);
    let y = draw_switches(app, ui, &c, y, track);
    let y = sub_heading(
        app,
        ui,
        "inspector_mix_sends",
        c.form.label_x,
        area.w - pad * 2.0,
        y,
        vocab::SUB_SENDS,
        None,
    );
    draw_sends(app, ui, &c, y, track, &scope)
}

/// `(ドラッグ中, 変調の深さをドラッグ中)`。横フェーダーと数値欄のどちらを動かしても 1 本のジェスチャー。
type RowDrag = (bool, bool);

/// 音量 (dB 目盛り) の横フェーダーと数値欄。0 dB に目印があり、ダブルクリックで 0 dB。左端は無音。
#[allow(clippy::too_many_arguments)]
fn gain_row(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    c: &MixCols,
    y: f32,
    id: (&'static str, u32, u32),
    amp: f32,
    set: impl Fn(f32) -> Edit<AppData>,
    modulation: Option<Modulation<'_, AppData>>,
) -> RowDrag {
    let scale = MeterScale::default();
    let zero = scale.db_to_frac(0.0);
    let style = SliderStyle { mark: Some(zero), ..SliderStyle::UNIPOLAR };
    let frac = scale.amp_to_frac(amp);
    let slider = ui.slider_at((id, "slider"), c.slider(y), frac, zero, &style, |f| set(scale.frac_to_amp(f)), modulation);
    // 数値はフェーダーが動いたフレームだけフェーダーの値を見せる (動いていないときは model の値そのもの)。
    let shown = if slider.displayed_value == frac { amp } else { scale.frac_to_amp(slider.displayed_value) };
    let desc = automation_value_display(&AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), None);
    let number = number_style(app, &desc, 0.1);
    let floor = desc.range.0;
    let resp = ui.scrubable_number_at(
        (id, "number"),
        c.number(y),
        (desc.to_display)(f64::from(shown)),
        0.0,
        // 下端は無音 (フェーダーの左端と同じ)。ドラッグ中・入力欄でも同じ表記にする。
        ScrubableNumberFormat::DecimalFloorLabeled { digits: 1, floor, label: "-inf" },
        &number,
        |db| {
            #[allow(clippy::cast_possible_truncation)]
            let amp = if db <= floor { 0.0 } else { (desc.from_display)(db) as f32 };
            set(amp)
        },
        None,
        // 変調の表示と深さのドラッグは横フェーダーだけ (同じものを 2 か所で編集させない)。
        None,
    );
    (slider.dragging || resp.dragging, slider.mod_dragging)
}

fn number_style(app: &AppData, desc: &AutomationValueDisplay, sensitivity: f32) -> ScrubableNumberStyle {
    ScrubableNumberStyle { sensitivity, range: Some(desc.range), unit: desc.unit, ..super::scrub_style(&app.theme) }
}

fn draw_master(app: &AppData, ui: &mut Ui<'_, AppData>, c: &MixCols, y: f32) -> f32 {
    form::label(ui, app, "inspector_mix_volume_label", vocab::FIELD_VOLUME, &c.form, y);
    let gain = app.cur.song_doc.song().master_gain;
    let set = |amp| Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetMasterGain(amp)));
    let (dragging, _) = gain_row(app, ui, c, y, ("inspector_mix_volume", MASTER_TRACK_ID, 0), gain, set, None);
    scrub_gesture::push(ui, app, ScrubGesture::MasterGain { surface: SURFACE }, dragging);
    y + FORM_ROW_PITCH
}

fn draw_volume(app: &AppData, ui: &mut Ui<'_, AppData>, c: &MixCols, y: f32, track: &Track, scope: &LiveParamScope) -> f32 {
    form::label(ui, app, "inspector_mix_volume_label", vocab::FIELD_VOLUME, &c.form, y);
    let id = track.id;
    let owner = ParamOwner::of_track(track);
    let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
    let volume = app.live_lane_value(scope, owner, &target, track.volume);
    let scale = MeterScale::default();
    let modulation =
        build_mod(app, target.clone(), f64::from(scale.amp_to_frac(volume)), ModControlDomain::FaderDb(scale), owner);
    let set = move |amp| {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetTrackVolume { track: id, amp }))
    };
    let (dragging, mod_dragging) =
        gain_row(app, ui, c, y, ("inspector_mix_volume", id, 0), volume, set, Some(modulation.modulation()));
    push_mod_depth_bracket(ui, app, SURFACE, id, &target, mod_dragging);
    push_param_gesture(ui, app, SURFACE, id, target, dragging);
    y + FORM_ROW_PITCH
}

/// 音量の下の L/R メーター。横フェーダーの溝と同じ x・同じ目盛り。
fn draw_meter(app: &AppData, ui: &mut Ui<'_, AppData>, c: &MixCols, y: f32, track_id: u32, index: usize) -> f32 {
    let (l, r) = app.cur.transport.live.track_peak_display.get(index).copied().unwrap_or((0.0, 0.0));
    let track = slider_track(c.slider(y));
    let style = LevelMeterStyle { scale: Some(MeterScale::default()), ..LevelMeterStyle::from_palette(&app.theme.core) };
    let rect = Rect { y, h: MIX_METER_H, ..track };
    ui.level_meter_horizontal(("inspector_mix_meter", track_id), rect, l, r, MeterBallistic::Peak, &style);
    y + MIX_METER_H + (FORM_ROW_PITCH - FORM_ROW_H) * 2.0
}

fn draw_pan(app: &AppData, ui: &mut Ui<'_, AppData>, c: &MixCols, y: f32, track: &Track, scope: &LiveParamScope) -> f32 {
    use common::automation::{norm_to_plain, plain_to_norm};
    form::label(ui, app, "inspector_mix_pan_label", vocab::FIELD_PAN, &c.form, y);
    let id = track.id;
    let owner = ParamOwner::of_track(track);
    let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan);
    let pan = app.live_lane_value(scope, owner, &target, track.pan);
    let norm = plain_to_norm(&target, f64::from(pan));
    let modulation: ModBuild = build_mod(app, target.clone(), f64::from(norm), ModControlDomain::Norm(None), owner);
    #[allow(clippy::cast_possible_truncation)]
    let set = move |pan: f64| {
        let pan = pan as f32;
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetTrackPan { track: id, pan }))
    };
    let slider = ui.slider_at(
        ("inspector_mix_pan", id),
        c.slider(y),
        norm,
        0.5,
        &SliderStyle::BIPOLAR,
        |v| set(norm_to_plain(&target, v)),
        Some(modulation.modulation()),
    );
    let desc = automation_value_display(&target, None);
    let number = ui.scrubable_number_at(
        ("inspector_mix_pan_number", id),
        c.number(y),
        norm_to_plain(&target, slider.displayed_value),
        0.0,
        desc.format,
        &number_style(app, &desc, 0.004),
        set,
        None,
        None,
    );
    push_mod_depth_bracket(ui, app, SURFACE, id, &target, slider.mod_dragging);
    push_param_gesture(ui, app, SURFACE, id, target, slider.dragging || number.dragging);
    y + FORM_ROW_PITCH
}

fn draw_switches(app: &AppData, ui: &mut Ui<'_, AppData>, c: &MixCols, y: f32, track: &Track) -> f32 {
    form::label(ui, app, "inspector_mix_switches_label", vocab::FIELD_TRACK_SWITCHES, &c.form, y);
    let id = track.id;
    let theme = &app.theme;
    let switches = [
        ("M", track.muted, style_mute(theme), AppEvent::ToggleTrackMute(id)),
        ("S", track.solo, style_solo(theme), AppEvent::ToggleTrackSolo(id)),
        ("R", track.armed, style_armed(theme), AppEvent::ToggleTrackArmed(id)),
    ];
    for (i, (label, on, style, event)) in switches.into_iter().enumerate() {
        ui.toggle_button_at(("inspector_mix_switch", id, i), label, c.form.value_part(y, 3, i), on, &style, move |_| {
            Edit::mutate(move |app: &mut AppData| app.handle_event(event))
        });
    }
    y + FORM_ROW_PITCH
}

/// センド 1 本 1 行と「+ センド」。
fn draw_sends(app: &AppData, ui: &mut Ui<'_, AppData>, c: &MixCols, mut y: f32, track: &Track, scope: &LiveParamScope) -> f32 {
    for send in &track.sends {
        draw_send(app, ui, c, y, track, scope, send);
        y += FORM_ROW_PITCH;
    }
    let src_track_id = track.id;
    ui.button_at(("inspector_mix_add_send", src_track_id), vocab::ADD_SEND, c.form.value(y), move || {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::OpenSendPicker { src_track_id }))
    });
    y + FORM_ROW_PITCH
}

fn draw_send(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    c: &MixCols,
    y: f32,
    track: &Track,
    scope: &LiveParamScope,
    send: &Send,
) {
    let (track_id, send_id) = (track.id, send.id);
    let key = |part: &'static str| ("inspector_mix_send", track_id, send_id, part);
    let dest = app.cur.song_doc.song().track_display_name(send.dest_track_id);
    form::label(ui, app, key("label"), &dest, &c.form, y);

    let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::SendGain { send_id, legacy_send_idx: None });
    let gain = app.live_lane_value(scope, ParamOwner::of_track(track), &target, send.gain);
    let set = move |gain| {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetSendGain { track_id, send_id, gain }))
    };
    // センドの量は変調の対象外 (engine がレーンしか掛けない、`mixer_strips` と同じ)。
    let (dragging, _) = gain_row(app, ui, c, y, ("inspector_mix_send_gain", track_id, send_id), gain, set, None);
    push_param_gesture(ui, app, SURFACE, track_id, target, dragging);

    let pre = send.mode == SendMode::PreFader;
    let mode = if pre { SendMode::PostFader } else { SendMode::PreFader };
    ui.toggle_button_at(key("prepost"), if pre { "Pre" } else { "Post" }, c.prepost(y), pre, &style_send_prepost(&app.theme), move |_| {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetSendMode { track_id, send_id, mode }))
    });
    let enabled = send.enabled;
    ui.toggle_button_at(key("mute"), "M", c.mute(y), !enabled, &style_send_mute(&app.theme), move |_| {
        let event = AppEvent::SetSendEnabled { track_id, send_id, enabled: !enabled };
        Edit::mutate(move |app: &mut AppData| app.handle_event(event))
    });
    ui.button_at_sized(key("remove"), "x", c.form.auto(y), 11.0, move || {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::RemoveSend { track_id, send_id }))
    });
}
