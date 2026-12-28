//! 字幕 (`builtin.video.subtitle` が映す Text クリップの見た目、`docs/plan_text_overlay.md` §4 P5)。r.md #158 で
//! 字幕デバイスの Par からクリップの帯へ移した (旧「Text Event」)。
//!
//! Text クリップを選んでいるとき、トラックに字幕デバイスが無ければ小見出し「字幕」の下に足すボタンを、あれば歌詞の出どころ / フォント / 揃え /
//! 位置 / 大きさ / 不透明度 / フェードを出し、めったに触らない塗り・縁・影・回転は詳細「字幕の細かい設定」
//! (最初は畳む) に入れる。文字 (本文) とミュートは帯の先頭の行 (`mod.rs`)。数値欄の値は選んでいるクリップ
//! 全部を畳んだ値 (割れていれば「—」)、編集は全部へ送る。

use daw_ui_core::{Edit, ScrubableNumberFormat, ScrubableNumberStyle, Ui};
use daw_ui_renderer::Rect;

use common::model::{
    AutomationTarget, ChainRef, Clip, EventFade, FONT_SIZE_PX_MAX, FONT_SIZE_PX_MIN, TextAlign, TextBuiltinParam,
    TextContent,
};

use super::super::form;
use super::super::layout::FORM_ROW_PITCH;
use super::super::{band, scrub_style, vocab};
use super::ClipFields;
use crate::app::{AppData, AppEvent, DiscreteClipEdit, InspectorScrubField};
use crate::event_device::DeviceEvent;
use crate::handler::inspector_selection::{fold_eq, fold_num};
use crate::state::inspector_view::{ClipBandKind, InspectorDetail};

const ALIGN_LABELS: &[&str] = &["左", "中央", "右"];

/// 選んでいる字幕クリップ全部 ([`AppData::selected_texts`])。
type Texts<'a> = [(&'a Clip, &'a TextContent)];

/// 小見出し「字幕」以下。字幕デバイスの無いトラックの Text クリップは画面に出ないので、足すボタンだけを出す。
pub(super) fn draw_subtitle(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ClipFields<'_, '_>, y: f32) -> f32 {
    let texts = app.selected_texts(f.sel);
    let (c, w) = (&f.c, f.w);
    let mut y = band::sub_heading(app, ui, "inspector_subtitle_head", c.label_x, w, y + 2.0, vocab::SUB_SUBTITLE, None);

    // 足す先は代表クリップの居るトラック (カーソルのトラックではない — 何トラックものクリップを選んでいると
    // 別のことがある)。
    if !f.rep.track.has_subtitle_device() {
        let rect = Rect { x: c.label_x, w, ..c.value(y) };
        if ui.button_at_clicked("inspector_add_subtitle", vocab::ADD_SUBTITLE_DEVICE, rect) {
            let chain = ChainRef::Track(f.rep.key.track_id);
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::Device(DeviceEvent::AddPlugin {
                    chain,
                    id: common::plugin_db::SUBTITLE_ID.to_string(),
                    open_gui: false,
                }));
            }));
        }
        return y + FORM_ROW_PITCH;
    }

    y = lyric_source_row(app, ui, f, &texts, y);

    // フォント: ボタンで font picker を開く (検索付き、↑↓ / ホバーでキャンバスにライブプレビュー)。
    form::label(ui, app, "inspector_text_font_label", vocab::FIELD_FONT, c, y);
    let font_label = match fold_eq(texts.iter().map(|(_, t)| t.font_family.as_str())) {
        Some("") => "(既定)",
        Some(family) => family,
        None => "\u{2014}",
    };
    if ui.button_at_clicked("inspector_text_font_button", font_label, c.value(y)) {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::OpenFontPicker)));
    }
    y += FORM_ROW_PITCH;

    // 揃え (選んでいる全部を畳む。割れていれば空)。
    form::label(ui, app, "inspector_text_align_label", vocab::FIELD_ALIGN, c, y);
    let align_idx = match fold_eq(texts.iter().map(|(_, t)| t.align)) {
        Some(TextAlign::Left) => 0,
        Some(TextAlign::Center) => 1,
        Some(TextAlign::Right) => 2,
        None => usize::MAX,
    };
    if let Some(picked) = ui.dropdown("inspector_text_align_dropdown", c.value(y), ALIGN_LABELS, align_idx) {
        let align = match picked {
            0 => TextAlign::Left,
            2 => TextAlign::Right,
            _ => TextAlign::Center,
        };
        ui.push_edit(form::broadcast(DiscreteClipEdit::TextAlign(align)));
    }
    y += FORM_ROW_PITCH;

    for (label, field) in [
        (vocab::FIELD_X, TextBuiltinParam::X),
        (vocab::FIELD_Y, TextBuiltinParam::Y),
        (vocab::FIELD_W, TextBuiltinParam::W),
        (vocab::FIELD_H, TextBuiltinParam::H),
        (vocab::FIELD_FONT_SIZE, TextBuiltinParam::FontSize),
        (vocab::FIELD_OPACITY, TextBuiltinParam::Opacity),
    ] {
        y = num_row(app, ui, f, &texts, y, label, field);
    }

    let fades: Vec<EventFade> = texts.iter().map(|(clip, _)| clip.window_fade()).collect();
    y = form::fade_rows(ui, app, c, y, ClipBandKind::Text, &fades, f.mod_owner());

    // めったに触らない見た目 (r.md #158 仕様 7): 最初は畳む。
    band::details(app, ui, c.label_x, w, y, InspectorDetail::SubtitleStyle, vocab::DETAIL_SUBTITLE_STYLE, |ui, y| {
        draw_style_details(app, ui, f, &texts, y)
    })
}

/// 歌詞: 「本文」(字幕の文字をそのまま出す) か、歌声トラックの歌詞をカラオケで出すか
/// (`TextContent::lyric_track`、`docs/plan_daw_screen_mv.md` P7)。選んでいる字幕全部を畳む (割れていれば空)。
fn lyric_source_row(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ClipFields<'_, '_>, texts: &Texts<'_>, y: f32) -> f32 {
    let c = &f.c;
    form::label(ui, app, "inspector_text_lyric_label", vocab::FIELD_LYRIC_SOURCE, c, y);
    let song = app.cur.song_doc.song();
    let vocals: Vec<(u32, &str)> = song.tracks.iter().filter(|t| t.is_voicevox_vocal()).map(|t| (t.id, t.name.as_str())).collect();
    let mut labels: Vec<&str> = vec!["(本文)"];
    labels.extend(vocals.iter().map(|(_, n)| *n));
    let idx = match fold_eq(texts.iter().map(|(_, t)| t.lyric_track)) {
        Some(None) => 0,
        Some(Some(id)) => vocals.iter().position(|(v, _)| *v == id).map_or(usize::MAX, |i| i + 1),
        None => usize::MAX,
    };
    if let Some(picked) = ui.dropdown("inspector_text_lyric_dropdown", c.value(y), &labels, idx) {
        let track = picked.checked_sub(1).and_then(|i| vocals.get(i)).map(|(id, _)| *id);
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            let clips = app.inspector_target_refs();
            app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetSubtitleTrack { clips, track }));
        }));
    }
    y + FORM_ROW_PITCH
}

/// 詳細の中身: 回転と、塗り / 縁 / 影。
fn draw_style_details(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ClipFields<'_, '_>,
    texts: &Texts<'_>,
    y: f32,
) -> f32 {
    let (c, w) = (&f.c, f.w);
    let mut y = num_row(app, ui, f, texts, y, vocab::FIELD_ROTATION, TextBuiltinParam::Rotation);
    // アルファの欄名は「不透明度」(「A」だと右の自動化の「A」と並んで紛れる)。
    let (r, g, b, a) = (vocab::FIELD_R, vocab::FIELD_G, vocab::FIELD_B, vocab::FIELD_OPACITY);
    let groups: [(&str, &[(&str, TextBuiltinParam)]); 3] = [
        (
            vocab::SUB_FILL,
            &[(r, TextBuiltinParam::FillR), (g, TextBuiltinParam::FillG), (b, TextBuiltinParam::FillB), (a, TextBuiltinParam::FillA)],
        ),
        (
            vocab::SUB_OUTLINE,
            &[
                (r, TextBuiltinParam::OutlineR),
                (g, TextBuiltinParam::OutlineG),
                (b, TextBuiltinParam::OutlineB),
                (a, TextBuiltinParam::OutlineA),
                (vocab::FIELD_OUTLINE_W, TextBuiltinParam::OutlineWidth),
            ],
        ),
        (
            vocab::SUB_SHADOW,
            &[
                (r, TextBuiltinParam::ShadowR),
                (g, TextBuiltinParam::ShadowG),
                (b, TextBuiltinParam::ShadowB),
                (a, TextBuiltinParam::ShadowA),
                (vocab::FIELD_OFFSET_X, TextBuiltinParam::ShadowOffsetX),
                (vocab::FIELD_OFFSET_Y, TextBuiltinParam::ShadowOffsetY),
                (vocab::FIELD_BLUR, TextBuiltinParam::ShadowBlur),
            ],
        ),
    ];
    for (heading, fields) in groups {
        y = band::sub_heading(app, ui, ("inspector_text_group", heading), c.label_x, w, y + 2.0, heading, None);
        for &(label, field) in fields {
            y = num_row(app, ui, f, texts, y, label, field);
        }
    }
    y
}

/// 数値欄 1 行 (+「A」)。書式 / 範囲 / 送りは `TextContent::set_param` が収める範囲と一致させる。
fn num_row(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ClipFields<'_, '_>,
    texts: &Texts<'_>,
    y: f32,
    label: &str,
    field: TextBuiltinParam,
) -> f32 {
    use TextBuiltinParam as F;
    let c = &f.c;
    let (fmt, range, sensitivity): (ScrubableNumberFormat, Option<(f64, f64)>, f32) = match field {
        // 位置と大きさ (0..1)。
        F::X | F::Y | F::W | F::H => (ScrubableNumberFormat::Decimal(3), Some((0.0, 1.0)), 0.004),
        // 回転: 度 (書くときに -π..π へ折り返す。range は modulation の色帯用)。
        F::Rotation => (ScrubableNumberFormat::Decimal(1), Some((-180.0, 180.0)), 1.0),
        F::FontSize => {
            (ScrubableNumberFormat::Decimal(1), Some((f64::from(FONT_SIZE_PX_MIN), f64::from(FONT_SIZE_PX_MAX))), 0.5)
        }
        // 不透明度 / RGBA (0..1)。
        F::Opacity
        | F::FillR
        | F::FillG
        | F::FillB
        | F::FillA
        | F::OutlineR
        | F::OutlineG
        | F::OutlineB
        | F::OutlineA
        | F::ShadowR
        | F::ShadowG
        | F::ShadowB
        | F::ShadowA => (ScrubableNumberFormat::Decimal(3), Some((0.0, 1.0)), 0.004),
        // 縁の太さ / 影のぼかし (px, >= 0)。
        F::OutlineWidth | F::ShadowBlur => (ScrubableNumberFormat::Decimal(1), Some((0.0, 1024.0)), 0.5),
        // 影のずれ (px、上下とも自由)。
        F::ShadowOffsetX | F::ShadowOffsetY => (ScrubableNumberFormat::Decimal(1), None, 0.5),
    };
    let shown = |t: &TextContent| f64::from(if field == F::Rotation { t.param(field).to_degrees() } else { t.param(field) });
    let style = ScrubableNumberStyle { sensitivity, range, ..scrub_style(&app.theme) };
    let next = form::scrub_row(
        ui,
        app,
        c,
        y,
        text_field_id(field),
        label,
        fold_num(texts.iter().map(|(_, t)| shown(t))),
        // dblclick で戻す値 = 新しい字幕の既定値 (model の `Default` が SSoT、automation lane の既定値と同じ出どころ)。
        shown(&TextContent::default()),
        fmt,
        &style,
        InspectorScrubField::Text(field),
        f.mod_owner(),
        move |t, v| {
            // 回転だけ度 → radians。
            let value = if field == F::Rotation { (v as f32).to_radians() } else { v as f32 };
            AppEvent::SetClipTextParam { target: t, param: field, value }
        },
    );
    let on = f.automated(&AutomationTarget::TextBuiltin(field));
    form::auto_toggle(ui, app, (text_field_id(field), "auto"), c, y, on, move |_| toggle_text_automation(field, on));
    next
}

/// 数値欄の widget id (欄ごとに 1 つ。インスペクタに字幕の欄は 1 組しかない)。
fn text_field_id(field: TextBuiltinParam) -> &'static str {
    use TextBuiltinParam as F;
    match field {
        F::X => "inspector_text_x",
        F::Y => "inspector_text_y",
        F::W => "inspector_text_w",
        F::H => "inspector_text_h",
        F::Rotation => "inspector_text_rotation",
        F::FontSize => "inspector_text_font_size",
        F::Opacity => "inspector_text_opacity",
        F::FillR => "inspector_text_fill_r",
        F::FillG => "inspector_text_fill_g",
        F::FillB => "inspector_text_fill_b",
        F::FillA => "inspector_text_fill_a",
        F::OutlineR => "inspector_text_outline_r",
        F::OutlineG => "inspector_text_outline_g",
        F::OutlineB => "inspector_text_outline_b",
        F::OutlineA => "inspector_text_outline_a",
        F::OutlineWidth => "inspector_text_outline_w",
        F::ShadowR => "inspector_text_shadow_r",
        F::ShadowG => "inspector_text_shadow_g",
        F::ShadowB => "inspector_text_shadow_b",
        F::ShadowA => "inspector_text_shadow_a",
        F::ShadowOffsetX => "inspector_text_shadow_x",
        F::ShadowOffsetY => "inspector_text_shadow_y",
        F::ShadowBlur => "inspector_text_shadow_blur",
    }
}

/// 数値欄の「A」: この欄の text automation lane を足す / 外す。
fn toggle_text_automation(field: TextBuiltinParam, on: bool) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| {
        app.handle_event(if on {
            AppEvent::RemoveTextAutomationLane { field }
        } else {
            AppEvent::AddTextAutomationLane { field }
        });
    })
}
