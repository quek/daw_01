//! エディタの段の「歌詞」タブ (`docs/plan_daw_screen_mv.md` P6): 歌声トラックのクリップを曲順に縦に並べ、
//! 見出しの下に歌詞の本文を 1 行 = 1 フレーズの入力欄で並べる。行の右に読み (ノートへ流れるかな) を出し、
//! 合わないところ (読みの取得待ち / ノートが足りない / ノートが余る) に印を付ける。
//!
//! 入力欄は 1 行ずつ (本文の 1 行 = 1 フレーズ)。Enter / 外クリックで確定し、空にして確定するとその行を
//! 消す。末尾の空欄に書くと行を足す。確定は `LyricEvent::SetClipText` (本文の正本は
//! `MidiContent::lyric_text`、流し込みの規則は `common::lyric_text`)。リンクしたクリップは中身を共有する
//! ので 1 回だけ出す。

use std::collections::HashSet;

use common::lyric_text::{Alignment, UnitKind};
use common::model::{ClipContent, MidiContent};
use daw_ui_core::{Edit, TextInputStyle, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, ClipKey};
use crate::event_lyrics::LyricEvent;

const PAD: f32 = 6.0;
const FONT: f32 = 12.0;
const HEADER_H: f32 = 30.0;
const HEADING_H: f32 = 24.0;
const ROW_H: f32 = 26.0;
const NUM_W: f32 = 26.0;

/// 1 クリップ (中身) ぶん。
struct Sheet<'a> {
    clip: ClipKey,
    name: &'a str,
    start_beat: f64,
    linked: usize,
    content: &'a MidiContent,
}

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    let p = &app.theme.core;
    ui.panel("lyric_sheet_bg", area, p.panel, 0.0);
    let song = app.cur.song_doc.song();
    let vocals: Vec<&common::model::Track> = song.tracks.iter().filter(|t| t.is_voicevox_vocal()).collect();
    let header = Rect { x: area.x, y: area.y, w: area.w, h: HEADER_H };
    let Some(track) = app
        .cursor_track_id()
        .and_then(|id| vocals.iter().find(|t| t.id == id))
        .or_else(|| vocals.first())
        .copied()
    else {
        ui.label_at("lyric_sheet_none", "歌声トラックがありません", area.x + PAD, area.y + PAD + 4.0, FONT, p.text_dim);
        return;
    };
    draw_header(app, ui, header, &vocals, track.id);

    let sheets = sheets_of(song, track);
    let body = Rect { x: area.x, y: area.y + HEADER_H, w: area.w, h: (area.h - HEADER_H).max(1.0) };
    let content_h: f32 = sheets.iter().map(|s| HEADING_H + ROW_H * (raw_lines(&s.content.lyric_text).len() + 1) as f32).sum::<f32>() + PAD;
    ui.scroll_area("lyric_sheet_scroll", body, (body.w, content_h), |ui, offset| {
        let mut y = body.y - offset.1;
        for s in &sheets {
            y = draw_sheet(app, ui, s, Rect { x: body.x + PAD, y, w: (body.w - PAD * 2.0 - 10.0).max(1.0), h: 0.0 });
        }
    });
}

fn draw_header(app: &AppData, ui: &mut Ui<'_, AppData>, header: Rect, vocals: &[&common::model::Track], current: u32) {
    let p = &app.theme.core;
    let y = header.y + (HEADER_H - 22.0) / 2.0;
    ui.label_at("lyric_sheet_track_label", "歌声トラック", header.x + PAD, y + 5.0, FONT, p.text_dim);
    let names: Vec<&str> = vocals.iter().map(|t| t.name.as_str()).collect();
    let selected = vocals.iter().position(|t| t.id == current).unwrap_or(0);
    let rect = Rect { x: header.x + PAD + 80.0, y, w: 180.0, h: 22.0 };
    if let Some(i) = ui.dropdown("lyric_sheet_track", rect, &names, selected)
        && let Some(t) = vocals.get(i)
    {
        let id = t.id;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.press_track(id)));
    }
    let pending = app.voicevox.lyric_reading_inflight.values().filter(|t| t.elapsed() < crate::state::voicevox::LYRIC_READING_RETRY).count();
    let hint = if pending > 0 {
        format!("VOICEVOX に読みを問い合わせ中 ({pending})…")
    } else {
        "1 行 = 1 フレーズ。ルビは 明日(あした)、伸ばすノートは ー。Enter で確定".to_string()
    };
    ui.label_at("lyric_sheet_hint", &hint, rect.x + rect.w + PAD * 2.0, y + 5.0, FONT, p.text_dim);
}

/// トラックのクリップを曲順に、中身ごとに 1 つ。
fn sheets_of<'a>(song: &'a common::model::Song, track: &'a common::model::Track) -> Vec<Sheet<'a>> {
    let mut clips: Vec<&common::model::Clip> = track.clips.iter().collect();
    clips.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    let mut seen = HashSet::new();
    let mut out: Vec<Sheet<'a>> = Vec::new();
    for c in clips {
        if !seen.insert(c.content_id) {
            if let Some(s) = out.iter_mut().find(|s| s.clip.clip_id != c.id && song.clip_by_key(s.clip).is_some_and(|k| k.content_id == c.content_id)) {
                s.linked += 1;
            }
            continue;
        }
        let Some(ClipContent::Midi(content)) = song.clip_contents.get(&c.content_id) else { continue };
        let name = song.clip_content_names.get(&c.content_id).map_or("", String::as_str);
        out.push(Sheet { clip: ClipKey { track_id: track.id, clip_id: c.id }, name, start_beat: c.start_beat, linked: 1, content });
    }
    out
}

/// 本文の行 (改行で割っただけ。空行も 1 行)。空の本文は 0 行。
fn raw_lines(text: &str) -> Vec<&str> {
    if text.is_empty() { Vec::new() } else { text.split('\n').collect() }
}

/// 1 クリップぶんを `y` から描き、次の `y` を返す。
fn draw_sheet(app: &AppData, ui: &mut Ui<'_, AppData>, s: &Sheet<'_>, at: Rect) -> f32 {
    let p = &app.theme.core;
    let c = s.content;
    let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
    let (bar, beat) = common::timing::beat_to_bar_beat(s.start_beat, app.cur.song_doc.song().time_sig);
    let linked = if s.linked > 1 { format!("  (リンク ×{})", s.linked) } else { String::new() };
    let (status, bad) = sheet_status(&al, c);
    let heading = format!("{}  {}.{}{}  —  {}", if s.name.is_empty() { "クリップ" } else { s.name }, bar, beat.floor() as u32, linked, status);
    ui.label_at(("lyric_sheet_heading", s.clip.clip_id), &heading, at.x, at.y + 6.0, FONT, if bad { p.text_error } else { p.text });
    let mut y = at.y + HEADING_H;
    let lines = raw_lines(&c.lyric_text);
    let input_w = (at.w * 0.55).max(120.0);
    let mut start = 0usize;
    for i in 0..=lines.len() {
        let line = lines.get(i).copied().unwrap_or("");
        ui.label_at(("lyric_sheet_num", s.clip.clip_id, i), &if i < lines.len() { format!("{}", i + 1) } else { "+".into() }, at.x, y + 7.0, FONT, p.text_dim);
        let rect = Rect { x: at.x + NUM_W, y: y + 2.0, w: input_w, h: ROW_H - 4.0 };
        // 長い行の一部を直す欄なので、クリックで全選択せず、その位置にカーソルを置く。Enter で確定して抜ける。
        let style = TextInputStyle { select_all_on_focus: false, blur_on_enter: true, ..ui.text_input_style() };
        let resp = ui.text_input_at(("lyric_sheet_line", app.pk(), s.clip, i), rect, line, &style, |_| Edit::mutate(|_: &mut AppData| {}));
        if (resp.committed || resp.blurred)
            && let Some(new) = resp.committed_text
            && new != line
        {
            let text = replace_line(&lines, i, &new);
            let clip = s.clip;
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Lyrics(LyricEvent::SetClipText { clip, text }))));
        }
        if i < lines.len() {
            let parsed_idx = al.lines.iter().position(|l| l.range.start == start);
            let (reading, bad) = line_reading(c, &al, parsed_idx);
            let color = if bad { p.text_error } else { p.text_dim };
            ui.label_at(("lyric_sheet_reading", s.clip.clip_id, i), &reading, rect.x + rect.w + PAD * 2.0, y + 7.0, FONT, color);
        }
        start += line.len() + 1;
        y += ROW_H;
    }
    y
}

/// 本文の行 `i` を `new` に替えた本文 (`i` が末尾の次なら足す。空にした行は消す)。
fn replace_line(lines: &[&str], i: usize, new: &str) -> String {
    let mut v: Vec<&str> = lines.to_vec();
    let new = new.trim_end_matches(['\r', '\n']);
    if i >= v.len() {
        v.push(new);
    } else if new.trim().is_empty() {
        v.remove(i);
    } else {
        v[i] = new;
    }
    v.join("\n")
}

/// 見出しの状態 (`(文言, 合っていないか)`)。
fn sheet_status(al: &Alignment, c: &MidiContent) -> (String, bool) {
    if c.lyric_text.is_empty() {
        return (format!("ノート {} — 本文なし (ノートのかなで歌う)", c.notes.len()), false);
    }
    if al.unresolved.is_some() {
        return ("読みの分からない漢字があります (VOICEVOX の起動を待っています)".into(), true);
    }
    let morae = al.slots.len();
    let notes = c.notes.len();
    match morae.cmp(&notes) {
        std::cmp::Ordering::Equal => (format!("ノート {notes} / モーラ {morae}"), false),
        std::cmp::Ordering::Less => (format!("ノートが {} 余っています (ノート {notes} / モーラ {morae})", notes - morae), true),
        std::cmp::Ordering::Greater => (format!("ノートが {} 足りません (ノート {notes} / モーラ {morae})", morae - notes), true),
    }
}

/// 行の読み (流れるかなをモーラごとに空けて並べる。ノートの無いモーラは [ ] で囲む) と、合っていないか。
fn line_reading(c: &MidiContent, al: &Alignment, parsed_idx: Option<usize>) -> (String, bool) {
    let Some(li) = parsed_idx else { return (String::new(), false) };
    if al.unresolved.is_some_and(|(l, _)| l <= li) {
        let pending: Vec<String> = al
            .lines
            .get(li)
            .map(|l| {
                l.units
                    .iter()
                    .filter(|u| u.kind == UnitKind::Kanji && common::lyric_text::unit_morae(&c.lyric_text, u, &c.lyric_readings).is_none())
                    .map(|u| c.lyric_text[u.base.clone()].to_string())
                    .collect()
            })
            .unwrap_or_default();
        let what = if pending.is_empty() { "前の行".to_string() } else { pending.join("・") };
        return (format!("読み待ち: {what}"), true);
    }
    let paired = al.pairs.len();
    let mut bad = false;
    let mut out = String::new();
    for (k, slot) in al.slots.iter().enumerate().filter(|(_, s)| s.line == li) {
        if !out.is_empty() {
            out.push(' ');
        }
        if k < paired {
            out.push_str(&slot.kana);
        } else {
            bad = true;
            out.push('[');
            out.push_str(&slot.kana);
            out.push(']');
        }
    }
    (out, bad)
}
