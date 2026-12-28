//! r.md #158 仕様 3: 選択の帯 (クリップ / セル) の中身 (`docs/plan_rmd_158_inspector.md` §3 仕様 3 / §4)。
//!
//! クリップの設定はここ 1 か所に集める (同じ値の編集面は 1 つ): 帯の先頭に全種類で共通の欄 (名前 /
//! テキストクリップは本文、再生)、続いて種類ごとの欄 — 音声 (`audio.rs`)・画像 (`image.rs`)・歌声の声
//! (`voice.rs`)・読み上げ (`talk.rs`)・字幕 (`subtitle.rs`)。セルを選んでいれば末尾にローンチ (`launch.rs`)。
//! 歌声 / 読み上げ / 字幕は以前 VOICEVOX / 字幕デバイスの Par の中にあった (Par からは消した)。
//!
//! contract は他の帯の中身と同じ「`(app, ui, area, pad, 起点 y) -> 次の y`」。値は描き始めに 1 回だけ作った
//! 選択 ([`InspectorSelection`]) から読む (選択を引き直さない)。

mod audio;
mod image;
mod launch;
mod subtitle;
mod talk;
mod voice;
mod voice_picker;

pub(super) use launch::draw_scene_launch;

use daw_ui_core::{Edit, TextInputStyle, Ui};
use daw_ui_renderer::Rect;

use common::model::{AudioEvent, AutomationTarget};

use super::form::{self, FormCols};
use super::layout::FORM_ROW_PITCH;
use super::{band, toggle_audio_style, vocab};
use crate::app::{AppData, AppEvent, DiscreteClipEdit};
use crate::handler::inspector_selection::{ClipBand, InspectorSelection, ShownRun, fold_eq};
use crate::handler::selection_view::LiveClip;
use crate::state::inspector_view::ClipBandKind;

/// クリップの帯の欄を描く文脈: このフレームの選択と、その代表クリップ・欄の列。
pub(super) struct ClipFields<'a, 's> {
    pub sel: &'a InspectorSelection<'s>,
    /// 代表クリップ (種類ごとの欄の値の出どころ、変調の持ち主のトラック)。
    pub rep: LiveClip<'s>,
    pub c: FormCols,
    /// 帯の中の幅 (小見出しの罫線)。
    pub w: f32,
}

impl ClipFields<'_, '_> {
    /// 変調 (◉ / 深さドラッグ) の持ち主 = 代表クリップの居るトラック (値の broadcast 先・「A」のレーン
    /// ([`Self::automated`]) と同じ。compose はクリップのトラックの mod_routings を読む)。複数のトラックにまたがる
    /// 選択では、変調は代表クリップのトラックにだけ付く (「A」のレーンと同じ規則)。
    pub fn mod_owner(&self) -> u32 {
        self.rep.key.track_id
    }

    /// 代表クリップの居るトラックに `target` のレーンがあるか (欄の「A」の点灯。あれば押すと外す、無ければ足す)。
    pub fn automated(&self, target: &AutomationTarget) -> bool {
        self.rep.track.automation_lanes.iter().any(|l| l.target == *target)
    }
}

/// 選択の帯の中身: 選んでいるクリップの欄と、セルのローンチ。
pub(super) fn draw_clip_band_body(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    sel: &InspectorSelection<'_>,
    area: Rect,
    pad: f32,
    y: f32,
) -> f32 {
    let w = area.w - pad * 2.0;
    let c = form::cols(area.x + pad, w);
    let y = match (sel.rep(), sel.band) {
        (Some(rep), Some(band)) => draw_clip_fields(app, ui, &ClipFields { sel, rep, c, w }, band, y),
        _ => y,
    };
    launch::draw_cell_launch(app, ui, area, pad, y)
}

/// 共通の欄と種類ごとの欄。値は選んでいるクリップ全部を畳んだもの (割れていれば「—」/ 空 / 消灯)、編集は全部へ
/// (歌声の声 / 読み上げの話者とスケールも)。名前と本文 (と「ここから読む」) はクリップ 1 つの値なので、
/// 1 つだけ選んでいるときに出す (何本ものクリップを同じ名前 / 同じセリフにする操作は無い)。
/// 種類の違うクリップを一緒に選んでいれば、代表の種類の欄の上に「… だけに効く」を出す (共通の欄は全部に効く)。
fn draw_clip_fields(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ClipFields<'_, '_>, band: ClipBand, y: f32) -> f32 {
    let kind = band.kind;
    let mut y = y;
    if f.sel.single() {
        y = if kind == ClipBandKind::Text { text_body_row(app, ui, f, y) } else { name_row(app, ui, f, y) };
    }
    // 音声の欄の出どころ。無ければ音声の欄は出さない。
    let audio = if kind == ClipBandKind::Audio { app.selected_audio_runs(f.sel) } else { Vec::new() };
    // 逆再生は音声クリップにだけ効く: 種類が混ざっていれば共通の「再生」の行に並べず、音声の欄の先頭へ。
    y = playback_row(app, ui, f, y, if band.mixed() { &[] } else { &audio });
    if band.mixed() {
        let text = vocab::only_kind(kind, band.of_kind(), band.total());
        y = band::sub_heading(app, ui, "inspector_clip_only_kind", f.c.label_x, f.w, y + 2.0, &text, None);
    }
    match kind {
        ClipBandKind::Audio => audio::draw_audio_fields(app, ui, f, &audio, y),
        ClipBandKind::Image => image::draw_image_fields(app, ui, f, &app.selected_image_runs(f.sel), y),
        ClipBandKind::Midi => voice::draw_clip_voice(app, ui, f, y),
        ClipBandKind::Text => {
            let y = talk::draw_talk(app, ui, f, y);
            subtitle::draw_subtitle(app, ui, f, y)
        }
        // 映像クリップの速度は端の Shift ドラッグが唯一の編集面 (`ClipContent::Video` の doc)、
        // オートメーションクリップは中身をレーンで描く。どちらも共通の欄だけ。
        ClipBandKind::Video | ClipBandKind::Automation => y,
    }
}

/// 「名前」: 確定 (Enter / 欄の外のクリック) で改名する。既存の改名の流れ (`BeginRename` →
/// `RenameTextChanged` → `CommitRename`) を 1 つの Edit で通すので、アレンジのクリップの上の改名欄は
/// 出ない (同じ値の入力欄が 2 つ並ばない)。打っている間の文字は入力欄が持つ。
fn name_row(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ClipFields<'_, '_>, y: f32) -> f32 {
    let (rep, c) = (f.rep.key, &f.c);
    form::label(ui, app, "inspector_clip_name_label", vocab::FIELD_NAME, c, y);
    // Enter で確定して抜ける (欄に残ると、続けて押した Ctrl+Z が曲でなく欄の中の文字に効く)。
    let style = TextInputStyle { blur_on_enter: true, ..ui.text_input_style() };
    // id にタブとクリップを入れる: 入力中に選択やタブが変わっても、別のクリップへ確定しない。
    let resp = ui.text_input_at(
        ("inspector_clip_name", app.pk(), rep.track_id, rep.clip_id),
        c.value(y),
        app.cur.song_doc.song().content_name(f.rep.clip.content_id),
        &style,
        |_| Edit::mutate(|_: &mut AppData| {}),
    );
    if let Some(name) = resp.committed_text.filter(|_| resp.committed || resp.blurred) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            let target = crate::state::RenameTarget::Clip(rep);
            app.handle_event(AppEvent::BeginRename { target, surface: crate::state::RenameSurface::Header });
            app.handle_event(AppEvent::RenameTextChanged { target, text: name });
            app.handle_event(AppEvent::CommitRename(target));
        }));
    }
    y + FORM_ROW_PITCH
}

/// テキストクリップの本文 (読み上げがあるトラックでは「セリフ」、無ければ「文字」)。名前は本文そのものなので
/// 「名前」の欄は出さない (同じ値の編集面は 1 つ)。読み上げと字幕が同じ本文を使う。
///
/// 名前の欄と同じく、入力欄の id と確定先をタブとクリップに束ねる — 入力中にショートカット (Alt+D の複製 /
/// Ctrl+Tab のタブ切り替え) で選択が変わっても、打っていた本文を別のクリップへ書かない。確定する値は入力欄が
/// 持つ文字 (`committed_text`)。
fn text_body_row(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ClipFields<'_, '_>, y: f32) -> f32 {
    let (rep, c) = (f.rep.key, &f.c);
    let Some(text) = app.clip_text_of(f.rep.clip) else {
        return y;
    };
    let talks = f.rep.track.is_voicevox_vocal();
    form::label(ui, app, "inspector_text_body_label", if talks { vocab::FIELD_LINE } else { vocab::FIELD_TEXT }, c, y);
    // Enter で確定して抜ける (欄に残ると、続けて押した Ctrl+Z が曲でなく欄の中の文字に効く)。
    let style = TextInputStyle { blur_on_enter: true, ..ui.text_input_style() };
    let resp = ui.text_input_at(
        ("inspector_text_body", app.pk(), rep.track_id, rep.clip_id),
        c.value(y),
        &text.text,
        &style,
        |_| Edit::mutate(|_: &mut AppData| {}),
    );
    // Enter でも外クリック (blurred = focus loss) でも確定する (daw_01 #112)。
    if let Some(value) = resp.committed_text.filter(|_| resp.committed || resp.blurred) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SetClipTextContent { target: rep, value });
        }));
    }
    y + FORM_ROW_PITCH
}

/// 「再生」: [ミュート] (+ `audio` があれば [逆再生])。どちらも選んでいる全部を畳み、割れていれば消灯で出して、
/// 押すと全部をオンに揃える (ミュートは全種類で `Clip.muted` (SSoT) の 1 本、逆再生は音声クリップの片)。
fn playback_row(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ClipFields<'_, '_>,
    y: f32,
    audio: &[ShownRun<'_, AudioEvent>],
) -> f32 {
    let c = &f.c;
    form::label(ui, app, "inspector_clip_playback_label", vocab::FIELD_PLAYBACK, c, y);
    let muted = fold_eq(f.sel.items.iter().map(|cl| cl.clip.muted)) == Some(true);
    ui.toggle_button_at(
        "inspector_clip_mute",
        vocab::TOGGLE_MUTE,
        c.value_part(y, 2, 0),
        muted,
        &toggle_audio_style(&app.theme),
        move |_| form::broadcast(DiscreteClipEdit::Muted(!muted)),
    );
    if !audio.is_empty() {
        audio::reverse_toggle(app, ui, audio, c.value_part(y, 2, 1));
    }
    y + FORM_ROW_PITCH
}
