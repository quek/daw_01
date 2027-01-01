//! エディタの段の「歌詞」タブ (`docs/plan_daw_screen_mv.md` P6): 歌声トラックのクリップを曲順に、続けてランチャーの
//! セルを列の並び順に、縦に並べる。見出しの下に歌詞の本文を 1 行 = 1 フレーズの入力欄で並べる。行の右に読み
//! (ノートへ流れるかな) を出し、合わないところ (読みの取得待ち / ノートが足りない / ノートが余る) に印を付ける。
//!
//! 入力欄は 1 行ずつ (本文の 1 行 = 1 フレーズ)。Enter / 外クリックで確定し (確定する前に保存・終了・タブの切り替えをしても、
//! 打った字は曲に入る。`handler::lyric_edit`)、空にして確定するとその行を
//! 消す。Enter は次の行へ移る。終わりの行の次には空の欄が開き、書くと行を足す (打たずに離れれば消える。歌詞の無いクリップだけは、
//! 空の欄をいつも出す)。Tab / Shift+Tab は、クリップをまたいで次 / 前の欄へ移る。行を分ける (Alt / Ctrl / Shift + Enter)・前の行につなぐ (行の頭の Backspace)・
//! 複数の行を貼るのも、歌詞の帯と同じ (書き換えの計算は `common::lyric_lines`)。確定は `LyricEvent::SetClipText` (本文の正本は
//! `MidiContent::lyric_text`、ノートとの対応は `common::lyric_text`)。リンクしたクリップは中身を共有する
//! ので 1 回だけ出す (アレンジにもセルにもあれば、アレンジの側に)。

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use common::lyric_lines::{self, LineEdit, LinePlace};
use common::lyric_text::{Alignment, UnitKind};
use common::model::{Clip, ClipContent, ContentId, MidiContent, Song, Track};
use daw_ui_core::{Edit, LineOfText, LineStep, TextInputStyle, Ui, WidgetId, reveal_offset, text_input_wid};
use daw_ui_platform::PhysicalKey;
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, ClipKey};
use crate::event_lyrics::LyricEvent;
use crate::handler::lyric_edit::LyricEdit;
use crate::view::track_inspector::vocab::scene_title;

const PAD: f32 = 6.0;
const FONT: f32 = 12.0;
const HEADER_H: f32 = 30.0;
const HEADING_H: f32 = 24.0;
const ROW_H: f32 = 26.0;
const NUM_W: f32 = 26.0;
/// 押した所からこれより動いたら、次のダブルクリックにはならない。
const MOVED_PX: f32 = 5.0;

/// クリップの居る場所。
enum Place {
    /// アレンジ: 始まりの拍。
    Song(f64),
    /// ランチャーのセル: `Song::scenes` の中の並び順 (描く間だけの添字)。
    Scene(usize),
}

/// 1 クリップ (中身) ぶん。
struct Sheet<'a> {
    clip: ClipKey,
    name: &'a str,
    place: Place,
    linked: usize,
    content: &'a MidiContent,
}

/// 入力欄 1 つ。
struct Row<'a> {
    place: LinePlace,
    /// 本文の行の番号と字 (まだ無い行なら `None`)。
    line: Option<(usize, &'a str)>,
    /// 欄の鍵 ([`LineKeys`])。
    key: u64,
    /// 分けた所に開いた、まだ無い行か。
    blank: bool,
    /// このフレームに、カーソルをここに置いて開く。
    open_at: Option<usize>,
}

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    let p = &app.theme.core;
    ui.panel("lyric_sheet_bg", area, p.panel, 0.0);
    let song = app.cur.song_doc.song();
    let vocals: Vec<&Track> = song.tracks.iter().filter(|t| t.is_voicevox_vocal()).collect();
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

    let sheets: Vec<(Sheet<'_>, Vec<Row<'_>>)> = sheets_of(song, track).into_iter().map(|s| {
        let id = keys_id(app, &s);
        let keys = ui.widget_state::<LineKeys>(id).all();
        let focused = keys.into_iter().find(|key| ui.is_focused(text_input_wid(row_id(app, &s, *key))));
        let text = &s.content.lyric_text;
        let waits_at_end = app.waiting_lyric(s.clip, end_of(text)).is_some();
        let pointer = ui.raw_pointer().pos;
        let line_keys = ui.widget_state::<LineKeys>(id);
        line_keys.left_at.take_if(|(x, y)| !pointer.is_some_and(|p| (p.0 - *x).hypot(p.1 - *y) < MOVED_PX));
        let rows = line_keys.rows(text, focused, typing_in(app, s.clip), waits_at_end);
        (s, rows)
    }).collect();
    let body = Rect { x: area.x, y: area.y + HEADER_H, w: area.w, h: (area.h - HEADER_H).max(1.0) };
    let content_h: f32 = sheets.iter().map(|(_, rows)| HEADING_H + ROW_H * rows.len() as f32).sum::<f32>() + PAD;
    if let Some(top) = opening_top(&sheets) {
        let (x, y) = ui.scroll_offset("lyric_sheet_scroll");
        ui.set_scroll_offset("lyric_sheet_scroll", (x, reveal_offset(y, body.h, top, top + ROW_H)));
    }
    take_tab(app, ui, &sheets);
    ui.scroll_area("lyric_sheet_scroll", body, (body.w, content_h), |ui, offset| {
        let mut y = body.y - offset.1;
        for (s, rows) in &sheets {
            y = draw_sheet(app, ui, s, rows, Rect { x: body.x + PAD, y, w: (body.w - PAD * 2.0 - 10.0).max(1.0), h: 0.0 });
        }
    });
}

fn draw_header(app: &AppData, ui: &mut Ui<'_, AppData>, header: Rect, vocals: &[&Track], current: u32) {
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
    let pending = app.voicevox.lyric_readings_asked();
    let hint = if pending > 0 {
        format!("VOICEVOX に読みを問い合わせ中 ({pending})…")
    } else {
        "1 行 = 1 フレーズ。ルビは 明日(あした)・迷う(お)、伸ばすノートは ー。Enter / Tab で次の行へ、Shift+Enter で行を分ける".to_string()
    };
    ui.label_at("lyric_sheet_hint", &hint, rect.x + rect.w + PAD * 2.0, y + 5.0, FONT, p.text_dim);
}

/// トラックのクリップを曲順に、続けてランチャーのセルを列の並び順に、中身ごとに 1 つ (リンクは先に出た方にまとめる)。
fn sheets_of<'a>(song: &'a Song, track: &'a Track) -> Vec<Sheet<'a>> {
    let mut clips: Vec<&Clip> = track.clips.iter().collect();
    clips.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    let clips = clips.into_iter().map(|c| (c, Place::Song(c.start_beat)));
    let cells = song.scenes.iter().enumerate().filter_map(|(i, s)| Some((&track.session_clip(s.id)?.clip, Place::Scene(i))));
    let mut out: Vec<Sheet<'a>> = Vec::new();
    let mut shown: HashMap<ContentId, usize> = HashMap::new();
    for (c, place) in clips.chain(cells) {
        let Some(ClipContent::Midi(content)) = song.clip_contents.get(&c.content_id) else { continue };
        match shown.entry(c.content_id) {
            Entry::Occupied(e) => out[*e.get()].linked += 1,
            Entry::Vacant(e) => {
                e.insert(out.len());
                let clip = ClipKey { track_id: track.id, clip_id: c.id };
                out.push(Sheet { clip, name: song.content_name(c.content_id), place, linked: 1, content });
            }
        }
    }
    out
}

/// 見出しの、合い具合の前まで: 名前・場所 (曲の小節.拍 / ランチャーの列の名前)・リンクの数。
fn heading(song: &Song, s: &Sheet<'_>) -> String {
    let place = match s.place {
        Place::Song(start) => {
            let (bar, beat) = common::timing::beat_to_bar_beat(start, song.time_sig);
            format!("{bar}.{}", beat.floor() as u32)
        }
        Place::Scene(i) => scene_title(&song.scenes[i].display_name(i)),
    };
    let linked = if s.linked > 1 { format!("  (リンク ×{})", s.linked) } else { String::new() };
    format!("{}  {place}{linked}", if s.name.is_empty() { "クリップ" } else { s.name })
}

fn keys_id(app: &AppData, s: &Sheet<'_>) -> WidgetId {
    WidgetId::ROOT.child(("lyric_sheet_line_keys", app.pk(), s.clip))
}

/// クリップ `clip` の欄で打っていれば、その欄。
fn typing_in(app: &AppData, clip: ClipKey) -> Option<&LyricEdit> {
    app.cur.peph.lyric_sheet.iter().find(|e| e.clip == clip)
}

/// このフレームに描いた欄。
#[derive(Default)]
struct Drawn {
    /// 打っている欄を描いた。
    typing: bool,
    /// focus のある欄と、前のフレームのそれ。
    focused: Option<WidgetId>,
    last_focused: Option<WidgetId>,
}

fn drawn_id() -> WidgetId {
    WidgetId::ROOT.child(b"lyric_sheet_drawn")
}

fn send(ui: &mut Ui<'_, AppData>, ev: LyricEvent) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Lyrics(ev))));
}

/// 打っている欄が、このフレームに描かれなかったら (エディタを閉じた・別のタブやトラックにした)、打った字を書いて閉じる。focus と欄の中の
/// 文も捨てる (残すと、また描いたときに、もう 1 度書かれる)。root がエディタの段の後に呼ぶ。
pub(crate) fn close_if_unseen(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let drawn = ui.widget_state::<Drawn>(drawn_id());
    let (typing, focused) = (std::mem::take(&mut drawn.typing), drawn.focused.take());
    let last = std::mem::replace(&mut drawn.last_focused, focused);
    if let Some(gone) = last.filter(|last| focused != Some(*last) && ui.is_focused(*last)) {
        ui.clear_focus_if_focused(gone);
        ui.remove_widget_state(gone);
    }
    if let Some(edit) = app.cur.peph.lyric_sheet.first().filter(|_| !typing) {
        send(ui, LyricEvent::SheetClosed { clip: edit.clip, key: edit.serial, write: true });
    }
}

/// 欄の id。
fn row_id(app: &AppData, s: &Sheet<'_>, key: u64) -> impl std::hash::Hash + Copy + use<> {
    ("lyric_sheet_line", app.pk(), s.clip, key, app.cur.peph.lyric_sheet_ended)
}

/// このフレームに開く欄の、並びの中での上端。
fn opening_top(sheets: &[(Sheet<'_>, Vec<Row<'_>>)]) -> Option<f32> {
    let mut y = 0.0;
    for (_, rows) in sheets {
        y += HEADING_H;
        if let Some(i) = rows.iter().position(|r| r.open_at.is_some()) {
            return Some(y + ROW_H * i as f32);
        }
        y += ROW_H * rows.len() as f32;
    }
    None
}

/// Tab / Shift+Tab: 打っている欄を放し (書くのは [`draw_row`])、次 / 前の欄を開く。端では動かない。欄を描く前に呼ぶ。
fn take_tab(app: &AppData, ui: &mut Ui<'_, AppData>, sheets: &[(Sheet<'_>, Vec<Row<'_>>)]) {
    let all = || sheets.iter().flat_map(|(s, rows)| rows.iter().map(move |row| (s, row)));
    let Some((from, row)) = all().find(|(s, row)| ui.is_focused(text_input_wid(row_id(app, s, row.key)))) else { return };
    let mods = ui.pointer().modifiers;
    if mods.ctrl || mods.alt {
        return;
    }
    let wid = text_input_wid(row_id(app, from, row.key));
    // 描画が遅いと、続けて押した分が 1 フレームにまとまる。
    let steps = ui.take_focused_key_presses(wid, &[PhysicalKey::Tab]).len();
    if steps == 0 {
        return;
    }
    let typing = app.cur.peph.lyric_sheet.iter().find(|e| (e.clip, e.serial) == (from.clip, row.key));
    if typing.is_some() && app.lyric_must_wait(from.clip) {
        send(ui, LyricEvent::Refused { clip: from.clip });
        return;
    }
    // 打っていない空の欄は、離れれば消えるので、行き先にしない (歌詞の無いクリップの 1 行目と、字が待っている欄は残る)。
    let is_from = |s: &Sheet<'_>, r: &Row<'_>| (s.clip, r.key) == (from.clip, row.key);
    let stays = |s: &Sheet<'_>, r: &Row<'_>| {
        r.line.is_some() || s.content.lyric_text.is_empty() || app.waiting_lyric(s.clip, r.place).is_some()
    };
    let fields: Vec<_> = all().filter(|(s, r)| is_from(s, r) || stays(s, r)).collect();
    let Some(now) = fields.iter().position(|(s, r)| is_from(s, r)) else { return };
    let to = if mods.shift { now.saturating_sub(steps) } else { (now + steps).min(fields.len() - 1) };
    if to == now {
        return;
    }
    let (sheet, target) = fields[to];
    let mut place = target.place;
    if let Some(edit) = typing.filter(|_| sheet.clip == from.clip) {
        // いまの欄を書くと、同じ本文の下の行がずれる。
        let text = &from.content.lyric_text;
        let wrote = edit.place_in(text).unwrap_or(row.place);
        let (new, _) = lyric_lines::retype_line(text, wrote, edit.shown(row.line.map_or("", |(_, line)| line)));
        place = lyric_lines::after_write(place, wrote, new.len().cast_signed() - text.len().cast_signed());
    }
    ui.clear_focus_if_focused(wid);
    ui.widget_state::<LineKeys>(keys_id(app, sheet)).opening = Some((place, usize::MAX));
}

/// 本文の行 (改行で割っただけ。空行も 1 行)。空の本文は 0 行。
fn raw_lines(text: &str) -> Vec<&str> {
    if text.is_empty() { Vec::new() } else { text.split('\n').collect() }
}

/// 終わりの行の下 (終わりが空の行でも、それを埋めない)。
fn end_of(text: &str) -> LinePlace {
    LinePlace::New(if text.is_empty() { 0 } else { text.len() + 1 })
}

/// 1 クリップぶんを `y` から描き、次の `y` を返す。
fn draw_sheet(app: &AppData, ui: &mut Ui<'_, AppData>, s: &Sheet<'_>, rows: &[Row<'_>], at: Rect) -> f32 {
    let p = &app.theme.core;
    let c = s.content;
    let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
    let (status, bad) = sheet_status(&al, c);
    let heading = format!("{}  —  {status}", heading(app.cur.song_doc.song(), s));
    ui.label_at(("lyric_sheet_heading", s.clip.clip_id), &heading, at.x, at.y + 6.0, FONT, if bad { p.text_error } else { p.text });
    let mut y = at.y + HEADING_H;
    let input_w = (at.w * 0.55).max(120.0);
    let (mut removed, mut inserted) = (None, None);
    for (i, row) in rows.iter().enumerate() {
        let number = row.line.map_or_else(|| "+".into(), |(n, _)| format!("{}", n + 1));
        ui.label_at(("lyric_sheet_num", s.clip.clip_id, i), &number, at.x, y + 7.0, FONT, p.text_dim);
        let rect = Rect { x: at.x + NUM_W, y: y + 2.0, w: input_w, h: ROW_H - 4.0 };
        if let Some(step) = draw_row(app, ui, s, row, rect) {
            let (before, after) = (raw_lines(&c.lyric_text), raw_lines(&step.text));
            if after.len() < before.len() {
                removed = row.line.map(|(n, _)| n);
            } else if after.len() > before.len() && row.blank {
                inserted = Some((i, after[i].to_string()));
            }
            if let Some(open) = step.open {
                let keys = ui.widget_state::<LineKeys>(keys_id(app, s));
                // 書けない間にほかの行から移るだけなら、待っている字のある空の行は残す。
                if row.blank || step.text != c.lyric_text {
                    keys.blank = None;
                }
                keys.opening = Some(open);
                (removed, inserted) = (None, None);
            }
            if step.text != c.lyric_text {
                send(ui, LyricEvent::SetClipText { clip: s.clip, text: step.text });
            }
        }
        if let (LinePlace::Line(start), Some(_)) = (row.place, row.line) {
            let parsed_idx = al.lines.iter().position(|l| l.range.start == start);
            let (reading, bad) = line_reading(c, &al, parsed_idx);
            let color = if bad { p.text_error } else { p.text_dim };
            ui.label_at(("lyric_sheet_reading", s.clip.clip_id, i), &reading, rect.x + rect.w + PAD * 2.0, y + 7.0, FONT, color);
        }
        y += ROW_H;
    }
    if let Some(i) = removed {
        ui.widget_state::<LineKeys>(keys_id(app, s)).remove(i);
    }
    if let Some((i, line)) = inserted {
        ui.widget_state::<LineKeys>(keys_id(app, s)).insert(i, line);
    }
    y
}

/// 欄で確定した本文と、続けて開く欄 `(行, カーソル)`。
struct Written {
    text: String,
    open: Option<(LinePlace, usize)>,
}

/// 入力欄 1 つを描く。
fn draw_row(app: &AppData, ui: &mut Ui<'_, AppData>, s: &Sheet<'_>, row: &Row<'_>, rect: Rect) -> Option<Written> {
    let text = &s.content.lyric_text;
    let line = row.line.map_or("", |(_, line)| line);
    let typing = app.cur.peph.lyric_sheet.iter().find(|e| (e.clip, e.serial) == (s.clip, row.key));
    // 打った字をいま曲に書けなければ、Enter でも欄を離れず、理由を出す。
    let refused = app.lyric_must_wait(s.clip);
    // 途中で曲に書いた欄は、写しの方が正しい所を指す (本文が空になると、手前に空の行があったかは本文から分からない)。
    let place = typing.and_then(|e| e.place_in(text)).unwrap_or(row.place);
    let waiting = if typing.is_some() { None } else { app.waiting_lyric(s.clip, place) };
    // 長い行の一部を直す欄なので、クリックで全選択せず、その位置にカーソルを置く。Enter で次の行へ移った・分けた直後の Ctrl+Z は、
    // いま書いたことに効く。
    let mods = ui.pointer().modifiers;
    let moves_on = typing.is_none() && !(mods.shift || mods.ctrl || mods.alt);
    let style = TextInputStyle {
        select_all_on_focus: false,
        blur_on_enter: !refused || moves_on,
        undo_to_app_until_edited: true,
        line_of_text: (!refused).then(|| LineOfText { first: lyric_lines::is_first(text, place) }),
        ..ui.text_input_style()
    };
    let id = row_id(app, s, row.key);
    if let Some(caret) = row.open_at {
        ui.focus_text_input(id, caret);
    }
    let (clip, key) = (s.clip, row.key);
    let resp = ui.text_input_at(id, rect, typing.or(waiting).map_or(line, |e| e.shown(line)), &style, move |text| {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Lyrics(LyricEvent::SheetTyped { clip, key, place, text })))
    });
    let focused = ui.is_focused(text_input_wid(id));
    let pointer = ui.raw_pointer();
    let keys = ui.widget_state::<LineKeys>(keys_id(app, s));
    if row.line.is_none() && resp.blurred && pointer.primary_just_pressed && resp.committed_text.as_ref().is_some_and(|t| t.trim().is_empty()) {
        keys.left_at = pointer.pos;
    }
    if row.blank && resp.line.is_none() && !focused && !refused && keys.left_at.is_none() {
        keys.blank = None;
    }
    let drawn = ui.widget_state::<Drawn>(drawn_id());
    drawn.typing |= typing.is_some();
    if focused {
        drawn.focused = Some(text_input_wid(id));
    }
    if waiting.is_some() && focused {
        send(ui, LyricEvent::SheetReturned { clip, key, place });
    } else if !focused && (resp.focused || typing.is_some()) {
        // 書くのは下 (Esc なら書かない)。いま書けなければ、書けるようになるまで打った字を残す。
        send(ui, LyricEvent::SheetClosed { clip, key, write: refused && resp.committed_text.is_some() });
    }
    let typed = resp.committed_text?;
    if refused && focused {
        send(ui, LyricEvent::Refused { clip });
    }
    if refused && (focused || !resp.committed) {
        return None;
    }
    let step = match resp.line {
        None => {
            // 打っている途中で保存していれば、開いたときの文に戻していても書く。
            let write = !refused && (resp.retyped || typing.is_some());
            let (text, at) = if write { lyric_lines::retype_line(text, place, &typed) } else { (text.clone(), place) };
            let next = if resp.committed { lyric_lines::next_line(&text, at) } else { None };
            // カーソルは終わりに (曲に書けるのを待っている字が出ていれば、その終わり)。
            return Some(Written { text, open: next.map(|next| (next, usize::MAX)) });
        }
        Some(LineStep::Split { at }) => lyric_lines::split_line(text, place, &typed, at),
        Some(LineStep::JoinPrevious) => lyric_lines::join_line(text, place, &typed)?,
        Some(LineStep::Pasted { at }) => lyric_lines::paste_lines(text, place, &typed, at),
    };
    let LineEdit { text, open, caret } = step;
    Some(Written { text, open: Some((open, caret)) })
}

/// 欄を、行の増減で番号がずれても見分ける鍵。欄の id に使う: 番号のままだと、ある行を空にして (行が消える) 下の行を押したとき、
/// 押した行の欄が、その番号に来た別の行の欄になる。まだ無い行の欄も鍵を持ち、打っている途中で曲に書いて行になっても
/// ([`Self::hold`])、同じ欄のまま続く。
struct LineKeys {
    lines: Vec<String>,
    /// `lines` の鍵。
    keys: Vec<u64>,
    /// 末尾に足す行の鍵 (欄が出ていなくても持つ)。
    end: u64,
    next: u64,
    /// 次に描くときに開く行と、その中のカーソル。
    opening: Option<(LinePlace, usize)>,
    /// 行の間に開いている、まだ無い行の場所 ([`LinePlace::New`] の位置) と鍵。
    blank: Option<(usize, u64)>,
    /// 空の欄を、打たずに押して離れた所。pointer がそこにある間は欄を残す: すぐ消すと行がずれて、ダブルクリックの 2 度目が別の行に当たる。
    left_at: Option<(f32, f32)>,
    /// 最後に開いた行の鍵と、そのときのカーソル。
    opened: Option<(u64, usize)>,
}

impl Default for LineKeys {
    fn default() -> Self {
        Self { lines: Vec::new(), keys: Vec::new(), end: 0, next: 1, opening: None, blank: None, left_at: None, opened: None }
    }
}

impl LineKeys {
    /// 出ているかもしれない欄の鍵。
    fn all(&self) -> Vec<u64> {
        self.keys.iter().copied().chain(self.blank.map(|b| b.1)).chain([self.end]).collect()
    }

    fn fresh(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    /// 本文 `text` の欄の並び。開く行があれば、ここで決めて忘れる。`focused` = 編集中の欄、`typing` = 打っている欄、
    /// `waits_at_end` = 末尾に足す字が、曲に書けるのを待っている。
    fn rows<'a>(&mut self, text: &'a str, focused: Option<u64>, typing: Option<&LyricEdit>, waits_at_end: bool) -> Vec<Row<'a>> {
        let lines = raw_lines(text);
        if self.opening.is_none() && self.lines != lines {
            match typing.and_then(|e| Some((e.serial, e.place_in(text)?))) {
                Some((key, place)) => self.hold(text, &lines, key, place),
                None => self.follow(text, &lines, focused),
            }
        }
        let keys = self.of(&lines).to_vec();
        let mut start = 0;
        let mut rows: Vec<Row<'a>> = Vec::with_capacity(lines.len() + 2);
        for (i, (line, key)) in lines.into_iter().zip(keys).enumerate() {
            rows.push(Row { place: LinePlace::Line(start), line: Some((i, line)), key, blank: false, open_at: None });
            start += line.len() + 1;
        }
        let end = end_of(text);
        let opening = self.opening.take().map(|(place, caret)| match place {
            LinePlace::New(at) if at >= text.len() => (end, caret),
            LinePlace::New(at) => {
                self.blank = Some((at, self.fresh()));
                (place, caret)
            }
            // 空の行だけが残る本文は、行が無いのと同じ。
            LinePlace::Line(_) if text.is_empty() => (end, caret),
            LinePlace::Line(_) => (place, caret),
        });
        let gap = self.blank.and_then(|(at, key)| Some((at, key, rows.iter().position(|r| r.place == LinePlace::Line(at))?)));
        self.blank = gap.map(|(at, key, _)| (at, key));
        if let Some((at, key, i)) = gap {
            rows.insert(i, Row { place: LinePlace::New(at), line: None, key, blank: true, open_at: None });
        }
        let at_end = focused == Some(self.end) || typing.is_some_and(|e| e.serial == self.end);
        let left = self.left_at.is_some() && self.blank.is_none();
        if text.is_empty() || waits_at_end || at_end || left || opening.is_some_and(|(place, _)| place == end) {
            rows.push(Row { place: end, line: None, key: self.end, blank: false, open_at: None });
        }
        if let Some((place, caret)) = opening
            && let Some(row) = rows.iter_mut().find(|r| r.place == place)
        {
            row.open_at = Some(caret);
            if row.line.is_some() {
                self.opened = Some((row.key, caret));
            }
        }
        rows
    }

    /// 打っている欄 `key` を閉じないまま本文が `text` に変わった (途中で曲に書いた・取り消した) とき、欄を行 `place` に付ける。
    fn hold(&mut self, text: &str, lines: &[&str], key: u64, place: LinePlace) {
        let was = self.keys.iter().position(|k| *k == key);
        self.blank = None;
        match place {
            LinePlace::Line(at) => {
                let i = text[..lyric_lines::line_at(text, at).start].matches('\n').count();
                if self.end == key {
                    self.end = self.fresh();
                }
                if was.is_none() && self.lines.len() + 1 == lines.len() {
                    // まだ無い行の欄が、行になった。
                    self.insert(i, lines[i].to_string());
                }
                self.of(lines);
                if let Some(moved) = self.keys.iter().position(|k| *k == key) {
                    self.keys[moved] = self.fresh();
                }
                if let Some(slot) = self.keys.get_mut(i) {
                    *slot = key;
                }
            }
            LinePlace::New(at) => {
                // 空にした行が消えた。
                if let Some(i) = was {
                    self.remove(i);
                }
                self.of(lines);
                if at < text.len() {
                    self.blank = Some((at, key));
                } else {
                    self.end = key;
                }
            }
        }
    }

    /// 欄の外で本文が `text` に変わった (分けた・つないだ・足した直後の取り消しなど) とき、編集中の欄が消えるなら、同じ所を開き直す。
    fn follow(&mut self, text: &str, lines: &[&str], focused: Option<u64>) {
        let old = self.lines.join("\n");
        let blank = self.blank.take();
        let Some(key) = focused else { return };
        let (place, caret) = if let Some((at, _)) = blank.filter(|b| b.1 == key) {
            (LinePlace::New(at), 0)
        } else {
            let Some(i) = self.keys.iter().position(|k| *k == key) else { return };
            self.of(lines);
            if self.keys.contains(&key) {
                return;
            }
            let start = old.split('\n').take(i).map(|l| l.len() + 1).sum();
            (LinePlace::Line(start), self.opened.filter(|o| o.0 == key).map_or(0, |o| o.1))
        };
        let (place, caret) = lyric_lines::follow(&old, text, place, caret);
        match (place, blank) {
            // 空の行の欄は、場所が動いても同じ欄。
            (LinePlace::New(at), Some((_, key))) if at < text.len() => self.blank = Some((at, key)),
            _ => self.opening = Some((place, caret)),
        }
    }

    /// 今の行 `lines` の鍵。行の数が同じなら、中身が変わっても同じ行とみなす。増減したら、頭と尻の同じ行の鍵を残す。
    fn of(&mut self, lines: &[&str]) -> &[u64] {
        if self.lines.len() != lines.len() {
            let max = self.lines.len().min(lines.len());
            let head = self.lines.iter().zip(lines).take_while(|(a, b)| a == *b).count();
            let tail = self.lines.iter().rev().zip(lines.iter().rev()).take(max - head).take_while(|(a, b)| a == *b).count();
            let first = self.next;
            self.next += (lines.len() - head - tail) as u64;
            self.keys.splice(head..self.lines.len() - tail, first..self.next);
        }
        if self.lines != lines {
            self.lines = lines.iter().map(|l| (*l).to_string()).collect();
        }
        &self.keys
    }

    /// 行 `i` を消す本文を送った (届く前に合わせておくので、同じ字の行が並んでいても取り違えない)。
    fn remove(&mut self, i: usize) {
        self.lines.remove(i);
        self.keys.remove(i);
    }

    /// 行 `i` に `line` を足す本文を送った ([`Self::remove`] と同じく、届く前に合わせる)。
    fn insert(&mut self, i: usize, line: String) {
        let key = self.fresh();
        self.lines.insert(i, line);
        self.keys.insert(i, key);
    }
}

/// 見出しの状態 (`(文言, 合っていないか)`)。
fn sheet_status(al: &Alignment, c: &MidiContent) -> (String, bool) {
    if c.lyric_text.is_empty() {
        return (format!("ノート {} — 歌詞なし (「ら」で歌う)", c.notes.len()), false);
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

#[cfg(test)]
mod tests {
    use common::model::{LaunchSettings, Note, Scene, SessionClip};

    use super::*;

    /// アレンジのクリップの後ろに、セルが列の並び順 (id の順ではない) で続く。中身が同じものは 1 つにまとまり、アレンジにもあれば
    /// アレンジの側に出て、セルもリンクの数に入る。セルの見出しはランチャーの列の名前 (無名なら並び順の番号)。
    #[test]
    fn アレンジのクリップに続けて_セルが列の並び順に並ぶ() {
        let scenes = [(30, ""), (10, "サビ"), (20, "")].map(|(id, name)| Scene { name: name.into(), ..Scene::new(id) }).into();
        let mut song = Song { scenes, ..Song::default() };
        let mut content = |name: &str| {
            let notes = vec![Note { id: 1, duration_beats: 1.0, pitch: 60, ..Note::default() }];
            song.alloc_content(ClipContent::Midi(MidiContent { notes, ..MidiContent::default() }), name.into())
        };
        let (early, late, chorus, last) = (content("A"), content("B"), content(""), content("D"));
        let clip = |id, start_beat, content_id| Clip { id, start_beat, length_beats: 4.0, content_id, ..Clip::default() };
        let cell = |scene_id, id, content_id| SessionClip { scene_id, clip: clip(id, 0.0, content_id), launch: LaunchSettings::default() };
        let mut track = Track { id: 1, clips: vec![clip(1, 8.0, late), clip(2, 0.0, early)], ..Track::default() };
        let shown = |track: &Track| sheets_of(&song, track).iter().map(|s| (s.clip.clip_id, heading(&song, s))).collect::<Vec<_>>();
        let want = |rows: &[(u32, &str)]| rows.iter().map(|&(id, h)| (id, h.to_string())).collect::<Vec<_>>();

        track.session_clips = vec![cell(10, 11, chorus), cell(20, 12, last), cell(30, 13, chorus)];
        assert_eq!(shown(&track), want(&[(2, "A  1.1"), (1, "B  3.1"), (13, "クリップ  列「1」  (リンク ×2)"), (12, "D  列「3」")]));
        track.session_clips[1].clip.content_id = late;
        assert_eq!(shown(&track), want(&[(2, "A  1.1"), (1, "B  3.1  (リンク ×2)"), (13, "クリップ  列「1」  (リンク ×2)")]));
        track.clips.clear();
        assert_eq!(shown(&track), want(&[(13, "クリップ  列「1」  (リンク ×2)"), (12, "B  列「3」")]));
        track.session_clips.pop();
        assert_eq!(shown(&track), want(&[(11, "クリップ  列「サビ」"), (12, "B  列「3」")]));
    }
}
