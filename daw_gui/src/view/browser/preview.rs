//! ブラウザの試聴欄: 再生 / 停止、波形 (MIDI はノート。押した所から鳴らす)、自動の切り替え、音量。

use std::sync::Arc;
use std::time::Instant;

use common::audio_decode::AudioOverview;
use daw_ui_core::theme::WaveformInk;
use daw_ui_core::widgets::toggle_button::ToggleButtonStyle;
use daw_ui_core::{SliderStyle, Ui};
use daw_ui_renderer::{LineBatch, LineSegment, Rect, TexturedQuad};

use super::{FONT, PAD, edit, send};
use crate::app::AppData;
use crate::browser_index::FileKind;
use crate::event_browser::BrowserEvent as Ev;
use crate::state::browser::{BrowserPrefs, ItemId, Preview, PreviewContent, PreviewNotes};
use crate::view::icons::{play_triangle, stop_square};

const TOP_H: f32 = 22.0;
const BOTTOM_H: f32 = 18.0;
const FACTS_H: f32 = 14.0;

/// 試聴欄の中の配置。
pub struct PreviewLayout {
    pub play: Rect,
    pub auto: Rect,
    pub sync: Rect,
    /// 見立て (形・種類・BPM・キー)。
    pub facts: Rect,
    pub wave: Rect,
    pub volume: Rect,
}

#[must_use]
pub fn layout(rect: Rect) -> PreviewLayout {
    let facts_y = rect.y + PAD + TOP_H + 2.0;
    let wave_y = facts_y + FACTS_H + 2.0;
    let bottom = rect.y + rect.h - 4.0 - BOTTOM_H;
    let right = rect.x + rect.w - PAD;
    PreviewLayout {
        play: Rect { x: rect.x + PAD, y: rect.y + PAD, w: 28.0, h: TOP_H },
        auto: Rect { x: right - 44.0, y: rect.y + PAD, w: 44.0, h: TOP_H },
        sync: Rect { x: right - 92.0, y: rect.y + PAD, w: 44.0, h: TOP_H },
        facts: Rect { x: rect.x + PAD, y: facts_y, w: (rect.w - 2.0 * PAD).max(1.0), h: FACTS_H },
        wave: Rect { x: rect.x + PAD, y: wave_y, w: (rect.w - 2.0 * PAD).max(1.0), h: (bottom - 4.0 - wave_y).max(1.0) },
        volume: Rect { x: right - 110.0, y: bottom, w: 110.0, h: BOTTOM_H },
    }
}

pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    let (p, prefs) = (&app.theme.core, &app.ui_prefs.browser);
    let preview = app.ui_ephemeral.browser.preview.as_ref();
    ui.panel("browser_preview_bg", rect, p.header, 0.0);
    ui.panel("browser_preview_edge", Rect { h: 1.0, ..rect }, p.border, 0.0);
    let l = layout(rect);

    if ui.button_at_clicked_sized("browser_preview_play", "", l.play, FONT) {
        send(ui, Ev::TogglePreview);
    }
    let ink = if preview.is_some() { p.text } else { p.text_faint };
    if preview.is_some_and(Preview::is_on) {
        ui.panel("browser_preview_stop", stop_square(l.play), ink, 1.0);
    } else {
        ui.push_lines(play_triangle(l.play, ink, None));
    }
    crate::view::hint::show(ui, l.play, "選んだ素材を試聴 / 停止  [→]");
    let style = ToggleButtonStyle { font_size: 11.0, radius: 3.0, ..ToggleButtonStyle::from_palette(p) };
    let _ = ui.toggle_button_at("browser_preview_auto", "自動", l.auto, prefs.auto_preview, &style, |on| edit(Ev::SetAutoPreview(on)));
    crate::view::hint::show(ui, l.auto, "選んだだけで試聴する");
    let _ = ui.toggle_button_at("browser_preview_sync", "同期", l.sync, prefs.sync_preview, &style, |on| edit(Ev::SetSyncPreview(on)));
    crate::view::hint::show(ui, l.sync, "ループを曲のテンポに合わせ、再生中は曲の拍に重ねてすぐ鳴らす。曲へ入れるときも、合わせた長さで入れる");

    let name_x = l.play.x + l.play.w + 8.0;
    let name = Rect { x: name_x, y: l.play.y + 4.0, w: (l.sync.x - 6.0 - name_x).max(1.0), h: 16.0 };
    let title = preview.and_then(|v| v.made.as_ref().map(|m| m.name.as_str().into()).or_else(|| Some(v.path.file_name()?.to_string_lossy())));
    ui.label_at_clipped("browser_preview_name", title.as_deref().unwrap_or(""), name, FONT, p.text);

    if let Some(facts) = preview.and_then(|v| facts_text(app, v)) {
        ui.label_at_clipped("browser_preview_facts", &facts, l.facts, 11.0, p.text);
    }
    let wave = draw_picture(app, ui, preview, l.wave);
    if let Some(wave) = wave {
        draw_wave(app, ui, preview, wave);
    }
    draw_volume(app, ui, l.volume);
    let info = Rect { x: l.wave.x, y: l.volume.y + 3.0, w: (l.volume.x - 8.0 - l.wave.x).max(1.0), h: 14.0 };
    ui.label_at_clipped("browser_preview_info", &info_text(app, preview), info, 10.0, p.text_dim);
}

fn draw_volume(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    let drag = daw_ui_core::WidgetId::ROOT.child("browser_volume_drag");
    let was = *ui.widget_state::<bool>(drag);
    let volume = app.ui_prefs.browser.volume;
    let set = |volume, commit| edit(Ev::SetPreviewVolume { volume, commit });
    let default = BrowserPrefs::default().volume;
    let resp = ui.slider_at("browser_preview_volume", rect, volume, default, &SliderStyle::UNIPOLAR, |v| set(v, false), None);
    *ui.widget_state(drag) = resp.dragging;
    // 保存するのは離したとき (と、ダブルクリックで戻したとき)。
    if !resp.dragging && (was || resp.displayed_value != volume) {
        ui.push_edit(set(resp.displayed_value, true));
    }
    crate::view::hint::show(ui, rect, "試聴の音量 (MIDI には効きません)");
}

/// 「ループ・キック・128 BPM・Am」。音からの推定には「約」「?」を付ける。
fn facts_text(app: &AppData, v: &Preview) -> Option<String> {
    if let Some(made) = &v.made {
        return Some(made.of.clone());
    }
    if !matches!(v.kind, FileKind::Audio | FileKind::Midi) {
        return None;
    }
    let b = &app.ui_ephemeral.browser;
    let row = b.cursor_index().map(|i| &b.rows[i]).filter(|r| matches!(r.item(), Some(ItemId::File(path)) if *path == v.path));
    let f = row.and_then(|r| r.facts).unwrap_or_else(|| crate::browser_rows::facts_of(&app.browser_places(), &v.path));
    let mut parts: Vec<String> = f.shape.iter().map(|s| s.label().to_string()).collect();
    parts.extend(f.tags.iter().map(|t| t.label().to_string()));
    parts.extend(f.bpm.map(|b| {
        let digits = usize::from((b - b.round()).abs() > 0.05);
        format!("{}{b:.digits$} BPM", if f.bpm_guessed { "約 " } else { "" })
    }));
    parts.extend(f.key.map(|k| format!("{}{}", k.label(), if f.key_guessed { "?" } else { "" })));
    (!parts.is_empty()).then(|| parts.join("・"))
}

fn info_text(app: &AppData, preview: Option<&Preview>) -> String {
    let Some(v) = preview else { return String::new() };
    let size = v.picture.as_ref().map(|p| format!("{} × {}", p.size.0, p.size.1));
    if let Some(error) = &v.error {
        return size.map_or_else(|| error.clone(), |size| format!("{size}  {error}"));
    }
    let sound = sound_text(app, v);
    match size {
        Some(size) if v.kind == FileKind::Image => size,
        Some(size) => format!("{size}  {sound}"),
        None => sound,
    }
}

fn sound_text(app: &AppData, v: &Preview) -> String {
    if v.picture.as_ref().and_then(|p| p.film).is_some_and(|f| !f.has_audio) {
        return format!("{}  音声なし", time_text(content_secs(app, v)));
    }
    match v.content.as_deref() {
        None if v.to_ask.is_some() => "▶ を押すと、鳴らして聴けます".into(),
        None if v.rendering => "鳴らしています…".into(),
        None => "読んでいます…".into(),
        Some(PreviewContent::Wave(w)) => {
            let channels = crate::view::audio_editor::channels_text(w.channels);
            format!("{}  {:.1} kHz  {channels}", time_text(content_secs(app, v)), f64::from(w.sample_rate) / 1000.0)
        }
        Some(PreviewContent::Notes(n)) => format!("{}  {} ノート", time_text(content_secs(app, v)), n.notes.len()),
    }
}

/// 中身の長さ (まだ読んでいなければ 0)。
fn content_secs(app: &AppData, v: &Preview) -> f64 {
    v.secs(f64::from(app.cur.song_doc.song().bpm))
}

fn time_text(secs: f64) -> String {
    if secs < 60.0 { format!("{secs:.2} 秒") } else { format!("{}:{:02}", secs as u64 / 60, secs as u64 % 60) }
}

/// 絵を `rect` に描き、波形を描く所 (画像なら無し) を返す。
fn draw_picture(app: &AppData, ui: &mut Ui<'_, AppData>, preview: Option<&Preview>, rect: Rect) -> Option<Rect> {
    let Some(v) = preview.filter(|v| matches!(v.kind, FileKind::Image | FileKind::Video)) else { return Some(rect) };
    let p = &app.theme.core;
    let (frame, wave) = if v.kind == FileKind::Image {
        (rect, None)
    } else {
        let w = (rect.h * 16.0 / 9.0).min(rect.w * 0.5).floor();
        let x = rect.x + w + PAD;
        (Rect { w, ..rect }, Some(Rect { x, w: (rect.x + rect.w - x).max(1.0), ..rect }))
    };
    ui.panel_with_border("browser_picture_bg", frame, p.inset_bg, p.border, 1.0, 2.0);
    if let Some(texture) = app.ui_ephemeral.browser.picture_texture.filter(|t| t.request == v.request) {
        let (w, h) = (texture.size.0.max(1) as f32, texture.size.1.max(1) as f32);
        // 小さい絵 (アイコン) は広げない。
        let scale = ((frame.w - 2.0) / w).min((frame.h - 2.0) / h).min(1.0);
        let (w, h) = (w * scale, h * scale);
        let at = Rect { x: (frame.x + (frame.w - w) * 0.5).round(), y: (frame.y + (frame.h - h) * 0.5).round(), w, h };
        ui.push_textured_quad(TexturedQuad::new(at, texture.handle));
    }
    wave
}

fn draw_wave(app: &AppData, ui: &mut Ui<'_, AppData>, preview: Option<&Preview>, rect: Rect) {
    let p = &app.theme.core;
    ui.panel_with_border("browser_preview_wave", rect, p.inset_bg, p.border, 1.0, 2.0);
    let Some(v) = preview else { return };
    match v.content.as_deref() {
        Some(PreviewContent::Wave(w)) => draw_peaks(app, ui, w, rect),
        Some(PreviewContent::Notes(n)) => draw_notes(app, ui, n, rect),
        None => {}
    }
    let secs = content_secs(app, v);
    if secs <= 0.0 {
        return;
    }
    if let Some((x, _)) = ui.take_primary_press_in_rect(rect) {
        send(ui, Ev::SeekPreview(f64::from((x - rect.x) / rect.w).clamp(0.0, 1.0) * secs));
    }
    if let Some(at) = v.position(Instant::now()) {
        ui.request_redraw();
        let x = (rect.x + (at / secs).min(1.0) as f32 * rect.w).round();
        let color = p.accent_line_on(p.inset_bg);
        ui.panel("browser_preview_head", Rect { x, y: rect.y, w: 1.0, h: rect.h }, color, 0.0);
    }
}

fn draw_peaks(app: &AppData, ui: &mut Ui<'_, AppData>, wave: &AudioOverview, rect: Rect) {
    let p = &app.theme.core;
    let color = p.waveform_for(p.inset_bg, WaveformInk::Normal);
    let (mid, half) = (rect.y + rect.h * 0.5, rect.h * 0.5 - 1.0);
    let (cols, count) = (rect.w.floor() as usize, wave.peaks.len());
    if count == 0 {
        return;
    }
    let segments: Vec<LineSegment> = (0..cols)
        .map(|c| {
            let from = c * count / cols;
            let to = ((c + 1) * count / cols).clamp(from + 1, count.max(from + 1));
            let (lo, hi) = wave.peaks[from..to.min(count)].iter().fold((0.0f32, 0.0f32), |(a, b), &(lo, hi)| (a.min(lo), b.max(hi)));
            let x = rect.x + c as f32 + 0.5;
            // 無音でも 1px の線は出す。
            LineSegment { a: [x, mid - hi.min(1.0) * half - 0.5], b: [x, mid - lo.max(-1.0) * half + 0.5], color }
        })
        .collect();
    ui.push_lines(LineBatch { segments: Arc::from(segments), line_width_px: 1.0, clip_rect: Some(rect) });
}

fn draw_notes(app: &AppData, ui: &mut Ui<'_, AppData>, content: &PreviewNotes, rect: Rect) {
    let pitches = content.notes.iter().map(|n| n.pitch);
    let (Some(lo), Some(hi)) = (pitches.clone().min(), pitches.max()) else { return };
    // 音域が狭くても、線が太くなりすぎないように 1 オクターブは見せる。
    let span = f32::from(hi - lo).max(12.0) + 1.0;
    let (sx, sy) = (rect.w / content.beats.max(1e-6) as f32, (rect.h - 4.0) / span);
    let segments: Vec<LineSegment> = content
        .notes
        .iter()
        .map(|n| {
            let x = rect.x + n.start_beat as f32 * sx;
            let y = rect.y + 2.0 + (f32::from(hi - n.pitch) + (span - 1.0 - f32::from(hi - lo)) * 0.5 + 0.5) * sy;
            LineSegment { a: [x, y], b: [x + (n.duration_beats as f32 * sx).max(1.0), y], color: app.theme.daw.tag_midi }
        })
        .collect();
    ui.push_lines(LineBatch { segments: Arc::from(segments), line_width_px: sy.clamp(1.0, 3.0), clip_rect: Some(rect) });
}
