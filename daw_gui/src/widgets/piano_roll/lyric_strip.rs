//! 歌詞の帯 (`docs/plan_lyric_strip.md`): 歌詞の 1 行を、それを歌うノートの真上に出し、その場で直す。
//!
//! 対象のトラックの歌詞を、クリップの順に 1 段で並べる。箱と字の位置は [`layout`]、欄の状態と曲への書き込みは
//! `handler::lyric_edit`。

mod layout;

use std::collections::{HashMap, HashSet};

use common::lyric_lines::{self, LinePlace};
use common::model::{Clip, ClipContent, ContentId, MidiContent, Song, Track};
use daw_ui_core::{LineOfText, TextInputStyle, text_input_wid};
use daw_ui_platform::PhysicalKey;

use self::layout::{Axis, LineBox, Look, RowKind};
use super::faint::dashed_outline;
use super::view_build::{SungContents, sung_content};
use super::*;
use crate::app::{AppData, AppEvent};
use crate::event_lyrics::LyricEvent;
use crate::handler::lyric_edit::{LyricEdit, LyricFinish};
use crate::view::hint;
use crate::view::inline_field::{self, InlineField};

const FONT_PX: f32 = 12.0;
/// 欄の最低の幅 (px)。
const FIELD_MIN_W: f32 = 140.0;

/// 帯に並べるクリップ 1 つ。
struct Shown<'a> {
    key: ClipKey,
    clip: &'a Clip,
    content: &'a MidiContent,
    /// 中身の 0 拍 (軸の拍)。
    origin: f64,
    /// ピアノロールに開いているか。
    open: bool,
}

/// 押した所: 開く行とカーソル。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Target {
    clip: ClipKey,
    content: ContentId,
    place: LinePlace,
    caret: usize,
    /// 歌詞の無いクリップの空いた所か。
    empty: bool,
}

#[derive(Default)]
struct StripState {
    /// 焦点を渡した欄 ([`LyricEdit::serial`])。
    focused: Option<u64>,
    /// 押している所。
    pressed: Option<Target>,
}

/// 帯の置き場所と、グリッドの描き方。
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    pub lane: Rect,
    /// 鍵盤の左端 (帯の左の鍵盤幅ぶんに見出しを置く)。
    pub gutter_x: f32,
    pub grid: Rect,
    pub view: PianoRollView,
    pub style: &'a PianoRollStyle,
}

/// 帯を描き、押したときと打ったときの操作を受ける。`notes` = 画面のノート、`selected` = 選んでいるノート。
pub(super) fn run(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    at: Place<'_>,
    (track, shown): (Option<u32>, &[ClipKey]),
    sung: &mut SungContents,
    notes: &[Note],
    selected: &[NoteKey],
) {
    let lane = at.lane;
    let song = app.cur.song_doc.song();
    let Some(track) = track.and_then(|id| song.track_by_id(id)).filter(|_| lane.h > 0.0) else { return };
    let edit = app.cur.peph.lyric_strip.edit.as_ref().filter(|e| e.clip.track_id == track.id);
    let clips = clips_of(app, track, shown, edit, at.view);
    let axis = Axis { lane, start: at.view.start_beat, px_per_beat: f64::from(lane.w) / at.view.len_beats.max(1e-6) };
    let boxes = boxes_of(song, track, &clips, sung, selected, axis, ui);

    draw_lane(app, ui, at);
    for (c, boxes) in clips.iter().zip(&boxes) {
        for b in boxes {
            draw_box(ui, b, c.open, lane);
        }
    }
    draw_playhead(app, ui, at.view, axis);

    let mut fields = Vec::new();
    let mut wrote = None;
    if let Some(edit) = edit
        && let Some(i) = clips.iter().position(|c| c.key == edit.clip)
    {
        let c = &clips[i];
        // 割った片にまたがる行は、どの片のノートも光らせる。
        let same = |o: &&Shown<'_>| o.clip.content_id == c.clip.content_id && common::model::same_beat(o.origin, c.origin);
        let pieces: Vec<ClipKey> = clips.iter().filter(same).map(|o| o.key).collect();
        light_notes(ui, at, sung_content(sung, c.clip.content_id, c.content), (edit.place, &pieces), notes);
        let x = field_x(c, &boxes[i], edit.place, axis);
        let (rect, delta) = edit_field(app, ui, c, edit, x, lane);
        fields.push(rect);
        wrote = delta.map(|d| (c.clip.content_id, edit.place, d));
        // 描かれた欄は、エディタが見えなくなったら root が閉じる。
        *ui.widget_state::<bool>(drawn_id()) = true;
    }
    fields.extend(waiting_fields(app, ui, &clips, &boxes, axis));
    press(app, ui, axis, &clips, &boxes, &fields, wrote);
}

fn drawn_id() -> WidgetId {
    WidgetId::ROOT.child(b"lyric_strip_drawn")
}

/// 欄が開いているのに、このフレームに帯が描かれなかったら (エディタを閉じた・別のタブにした)、打った字を書いて閉じる。
/// root がエディタの段の後に呼ぶ。
pub(crate) fn close_if_unseen(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let drawn = std::mem::take(ui.widget_state::<bool>(drawn_id()));
    let Some(edit) = app.cur.peph.lyric_strip.edit.as_ref().filter(|_| !drawn) else { return };
    finish(ui, edit.serial, edit.typed.clone().map_or(LyricFinish::Cancel, LyricFinish::Write));
}

fn send(ui: &mut Ui<'_, AppData>, ev: LyricEvent) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Lyrics(ev))));
}

fn finish(ui: &mut Ui<'_, AppData>, serial: u64, how: LyricFinish) {
    send(ui, LyricEvent::FinishEdit { serial, how });
}

/// 帯に並べるクリップ (曲の順)。セルは自分の時間軸に居るので 1 つだけ。アレンジでは開いていないクリップも、画面に掛かれば並べる。
fn clips_of<'a>(app: &'a AppData, track: &'a Track, shown: &[ClipKey], edit: Option<&LyricEdit>, view: PianoRollView) -> Vec<Shown<'a>> {
    let song = app.cur.song_doc.song();
    let of = |key: ClipKey| {
        let clip = song.clip_by_key(key)?;
        let ClipContent::Midi(content) = song.clip_contents.get(&clip.content_id)? else { return None };
        Some(Shown { key, clip, content, origin: song.editor_origin_beat(key), open: shown.contains(&key) })
    };
    let here = edit.map(|e| e.clip).into_iter().chain(app.pianoroll_target_in(shown)).chain(shown.iter().copied());
    if let Some(cell) = here.clone().find(|key| key.track_id == track.id).filter(|key| song.is_session_clip(*key)) {
        return of(cell).into_iter().collect();
    }
    let mut clips: Vec<&Clip> = track.clips.iter().collect();
    clips.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    // 手前のクリップの、ノートの足りない歌詞は、画面まで続いていることがある。
    let first = clips.partition_point(|c| c.song_window().1 < view.start_beat).saturating_sub(1);
    let end = view.start_beat + view.len_beats;
    let near = |(i, c): &(usize, &Clip)| *i >= first && c.start_beat <= end || edit.is_some_and(|e| e.clip.clip_id == c.id);
    clips.into_iter().enumerate().filter(near).filter_map(|(_, c)| of(ClipKey { track_id: track.id, clip_id: c.id })).collect()
}

fn boxes_of(
    song: &Song,
    track: &Track,
    clips: &[Shown<'_>],
    sung: &mut SungContents,
    selected: &[NoteKey],
    axis: Axis,
    ui: &mut Ui<'_, AppData>,
) -> Vec<Vec<LineBox>> {
    let mut groups: HashMap<ContentId, layout::Group<'_>> = HashMap::new();
    let mut rows: Vec<layout::ClipRows> = Vec::with_capacity(clips.len());
    for c in clips {
        let id = c.clip.content_id;
        let al = &sung_content(sung, id, c.content).al;
        let group = groups.entry(id).or_insert_with(|| {
            let same = track.clips.iter().filter(|o| o.content_id == id);
            layout::Group::new(if song.is_session_clip(c.key) { vec![c.clip] } else { same.collect() }, c.content, al)
        });
        let lit: HashSet<u32> = selected.iter().filter(|n| n.clip == c.key).map(|n| n.note).collect();
        rows.push(layout::rows_of(c.clip, group, al, &lit));
    }
    let placed: Vec<(f64, &layout::ClipRows)> = clips.iter().zip(&rows).map(|(c, rows)| (c.origin, rows)).collect();
    layout::place(&placed, axis, &mut |s| ui.measure_text(s, FONT_PX))
}

fn draw_lane(app: &AppData, ui: &mut Ui<'_, AppData>, at: Place<'_>) {
    let p = &*app.theme.core;
    let lane = at.lane;
    let whole = Rect { x: at.gutter_x, w: lane.x + lane.w - at.gutter_x, ..lane };
    ui.push_rect(RectCommand::uniform_radius(whole, p.header, 0.0));
    let gutter = Rect { x: at.gutter_x + 4.0, y: text_top(lane), w: (lane.x - at.gutter_x - 6.0).max(0.0), h: lane.h };
    ui.label_at_clipped("pr_lyric_lane_title", "歌詞", gutter, 11.0, p.text_dim);
}

fn text_top(lane: Rect) -> f32 {
    lane.y + ((lane.h - FONT_PX * 1.2) * 0.5).max(0.0)
}

fn draw_box(ui: &mut Ui<'_, AppData>, b: &LineBox, open: bool, lane: Rect) {
    if b.x1 <= lane.x || b.x0 >= lane.x + lane.w {
        return;
    }
    let p = ui.palette().clone();
    let rect = Rect { x: b.x0, y: lane.y + 1.0, w: b.x1 - b.x0, h: lane.h - 2.0 };
    let red = matches!(b.kind, RowKind::Missing | RowKind::Waiting | RowKind::Extra);
    let line = if red { p.text_error } else { p.border };
    let border = if open { line } else { Color::TRANSPARENT };
    ui.push_rect(RectCommand { rect, fill: p.panel_raised, border, border_width: 1.0, radius: [2.0; 4], clip_rect: Some(lane) });
    if !open {
        let ink = if red { p.text_error } else { p.text_dim };
        dashed_outline(rect, lane, |r| ui.push_rect(RectCommand::uniform_radius(r, ink, 0.0)));
    }
    let clip = Rect { x: rect.x + 1.0, w: (rect.w - 2.0).max(0.0), ..rect }.intersect(lane);
    for g in b.glyphs.iter().filter(|g| g.x < clip.x + clip.w && g.x + g.w > clip.x) {
        let mut color = match g.look {
            Look::Sung => p.text,
            Look::Dim => p.text_dim,
            Look::Missing => p.text_error,
        };
        if g.lit {
            let back = Rect { x: g.x - 1.0, y: rect.y + 1.0, w: g.w + 2.0, h: rect.h - 2.0 };
            ui.push_rect(RectCommand { clip_rect: Some(clip), ..RectCommand::uniform_radius(back, p.selection_warm, 2.0) });
            color = p.ink_for(p.selection_warm);
        }
        ui.push_text(GlyphArea {
            text: g.text.as_str().into(),
            left: g.x,
            top: text_top(lane),
            font_size: FONT_PX,
            line_height: FONT_PX * 1.2,
            color,
            clip_rect: Some(clip),
            ..GlyphArea::default()
        });
    }
}

/// playhead は grid と同じ色の線で帯も縦断する。
fn draw_playhead(app: &AppData, ui: &mut Ui<'_, AppData>, view: PianoRollView, axis: Axis) {
    if let Some(b) = view.playhead_beat
        && (view.start_beat..=view.start_beat + view.len_beats).contains(&b)
    {
        let line = Rect { x: axis.x(b) - 1.0, w: 2.0, ..axis.lane };
        ui.push_rect(RectCommand::uniform_radius(line, app.theme.daw.playhead, 0.0));
    }
}

/// 編集している行を歌うノートを光らせる。
fn light_notes(ui: &mut Ui<'_, AppData>, at: Place<'_>, sung: &super::view_build::SungContent, (place, clips): (LinePlace, &[ClipKey]), notes: &[Note]) {
    let LinePlace::Line(start) = place else { return };
    let al = &sung.al;
    let sings = |slot: usize| al.slots.get(slot).and_then(|s| al.lines.get(s.line)).is_some_and(|l| l.range.start == start);
    let lit: HashSet<u32> = al.pairs.iter().filter(|(_, slot)| sings(*slot)).map(|(id, _)| *id).collect();
    let border = ui.palette().selection_warm;
    for n in on_screen(notes, at.view).filter(|n| clips.contains(&n.id.clip) && lit.contains(&n.id.note)) {
        let r = note_geometry_to_rect(n.start_beat, n.main_len(), n.pitch, at.view, at.grid);
        let rect = Rect { x: r.x - 1.0, y: r.y - 1.0, w: r.w + 2.0, h: r.h + 2.0 };
        ui.push_rect(RectCommand { rect, fill: Color::TRANSPARENT, border, border_width: at.style.note_selected_border_w.max(2.0), radius: [3.0; 4], clip_rect: Some(at.grid) });
    }
}

/// 行 `place` の欄の左端: その行の箱。箱の無い行 (分けたばかりの空の行・記号だけの行) なら手前の行の右、それも無ければクリップの頭。
fn field_x(c: &Shown<'_>, boxes: &[LineBox], place: LinePlace, axis: Axis) -> f32 {
    let head = axis.x(c.origin + c.clip.content_window().0);
    let lines = || boxes.iter().filter(|b| b.kind != RowKind::Extra);
    match place {
        LinePlace::Line(at) => lines().find(|b| b.line.start == at).map(|b| b.x0),
        LinePlace::New(_) => None,
    }
    .or_else(|| {
        let (LinePlace::Line(at) | LinePlace::New(at)) = place;
        lines().filter(|b| b.line.start < at).map(|b| b.x1).max_by(f32::total_cmp)
    })
    .unwrap_or(head)
}

/// 曲に書けるのを待っている字を、欄の形で行の所に見せる。押せば続きを打てる。返り値は描いた場所。
fn waiting_fields(app: &AppData, ui: &mut Ui<'_, AppData>, clips: &[Shown<'_>], boxes: &[Vec<LineBox>], axis: Axis) -> Vec<Rect> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (c, boxes) in clips.iter().zip(boxes).filter(|(c, _)| seen.insert(c.clip.content_id)) {
        let text = c.content.lyric_text.as_str();
        for (edit, place) in app.waiting_lyrics(c.key).filter_map(|e| Some((e, e.place_in(text)?))) {
            let shown = edit.shown("");
            let rect = field_rect(ui, shown, field_x(c, boxes, place, axis), axis.lane);
            let id = field_id(app, edit);
            let style = TextInputStyle { font_size: FONT_PX, pad_x: layout::PAD, select_all_on_focus: false, ..ui.text_input_style() };
            let focused = inline_field::draw(ui, InlineField::Lyric(edit.serial), rect, |ui| {
                ui.text_input_at(id, rect, shown, &style, |_| Edit::mutate(|_: &mut AppData| {}));
                ui.is_focused(text_input_wid(id))
            });
            if focused {
                // 押した所にカーソルがあるので、欄になった後に焦点を渡し直さない。
                ui.widget_state::<StripState>(strip_id(app)).focused = Some(edit.serial);
                send(ui, LyricEvent::Returned { clip: c.key, serial: edit.serial });
            }
            out.push(rect);
        }
    }
    out
}

fn field_id(app: &AppData, edit: &LyricEdit) -> impl std::hash::Hash + Copy + use<> {
    ("lyric_strip_field", app.pk(), edit.serial)
}

/// 文 `text` を見せる欄の、`x` から始まる場所。
fn field_rect(ui: &mut Ui<'_, AppData>, text: &str, x: f32, lane: Rect) -> Rect {
    let need = ui.measure_text(text, FONT_PX) + layout::PAD * 2.0 + FONT_PX * 2.0;
    // 右端の近くでは、文の入る幅まで縮めて箱の左端に合わせる。
    let w = need.max(FIELD_MIN_W.min(lane.x + lane.w - x)).min(lane.w);
    // 画面の外へ流れた行の欄は、端に留める (描かれなくなった欄は、打った字を失う)。
    Rect { x: x.min(lane.x + lane.w - w).max(lane.x), y: lane.y, w, h: lane.h }
}

/// 欄を描き、打ったものを受ける。返り値は欄の場所と、書いて閉じたなら本文の伸び (byte)。
fn edit_field(app: &AppData, ui: &mut Ui<'_, AppData>, c: &Shown<'_>, edit: &LyricEdit, x: f32, lane: Rect) -> (Rect, Option<isize>) {
    let text = c.content.lyric_text.as_str();
    let line = lyric_lines::line_text(text, edit.place);
    let id = field_id(app, edit);
    let wid = text_input_wid(id);
    let strip = strip_id(app);
    if ui.widget_state::<StripState>(strip).focused.replace(edit.serial) != Some(edit.serial) {
        ui.focus_text_input(id, edit.caret);
    }
    // いま曲に書けなければ、Enter でも Tab でも欄を離れず、理由を出す。
    let refused = app.lyric_must_wait(edit.clip);
    // 行の一部を直す欄なので、クリックで全選択しない。閉じた直後と次の行を打つ前の Ctrl+Z は、いま書いたことに効く。
    let style = TextInputStyle {
        font_size: FONT_PX,
        pad_x: layout::PAD,
        trailing: 0.0,
        select_all_on_focus: false,
        blur_on_enter: !refused,
        undo_to_app_until_edited: true,
        line_of_text: (!refused).then(|| LineOfText { first: lyric_lines::is_first(text, edit.place) }),
    };
    let mods = ui.pointer().modifiers;
    // 描画が遅いと、続けて押した分が 1 フレームにまとまる。
    let tabs = if mods.ctrl || mods.alt { 0 } else { ui.take_focused_key_presses(wid, &[PhysicalKey::Tab]).len() };

    let rect = field_rect(ui, edit.shown(line), x, lane);
    let typed = std::rc::Rc::new(std::cell::RefCell::new(edit.typed.clone()));
    let (serial, now) = (edit.serial, std::rc::Rc::clone(&typed));
    let resp = inline_field::draw(ui, InlineField::Lyric(edit.serial), rect, |ui| {
        ui.text_input_at(id, rect, edit.shown(line), &style, move |new| {
            *now.borrow_mut() = Some(new.clone());
            Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Lyrics(LyricEvent::Typed { serial, text: new })))
        })
    });
    let typed = typed.take();
    if let (Some(step), Some(typed)) = (resp.line, &resp.committed_text) {
        finish(ui, serial, LyricFinish::Step { typed: typed.clone(), step });
    } else if let Some(typed) = resp.committed_text {
        // 打っている途中で保存していれば、開いたときの文ではなく、曲に書いた文と比べる。
        if typed == line {
            ui.clear_focus_if_focused(wid);
            finish(ui, serial, LyricFinish::Cancel);
            return (rect, None);
        }
        if ui.is_focused(wid) {
            send(ui, LyricEvent::Refused { clip: edit.clip });
            return (rect, None);
        }
        let (new, _) = lyric_lines::retype_line(text, edit.place, &typed);
        finish(ui, serial, LyricFinish::Write(typed));
        return (rect, (!refused).then(|| new.len().cast_signed() - text.len().cast_signed()));
    } else if tabs > 0 && refused {
        send(ui, LyricEvent::Refused { clip: edit.clip });
    } else if tabs > 0 {
        ui.clear_focus_if_focused(wid);
        finish(ui, serial, LyricFinish::Neighbor { typed, back: mods.shift, steps: tabs });
    } else if !ui.is_focused(wid) {
        // Esc。
        finish(ui, serial, LyricFinish::Cancel);
    }
    (rect, None)
}

fn strip_id(app: &AppData) -> WidgetId {
    WidgetId::ROOT.child((b"lyric_strip", app.pk()))
}

/// 帯を押して離したら、押した行を開く。`fields` = 欄の場所、`wrote` = このフレームに書いた行と、本文の伸び。
fn press(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    axis: Axis,
    clips: &[Shown<'_>],
    boxes: &[Vec<LineBox>],
    fields: &[Rect],
    wrote: Option<(ContentId, LinePlace, isize)>,
) {
    let lane = axis.lane;
    let pointer = ui.pointer();
    let pos = pointer.pos.filter(|(x, y)| lane.contains(*x, *y) && !fields.iter().any(|f| f.contains(*x, *y)));
    let hit = pos.filter(|_| !ui.has_open_popups()).and_then(|(x, _)| target_at(ui, x, axis, clips, boxes));
    // ほかの部品をドラッグして通っただけのときは、カーソルを変えない。
    let dragging = pointer.primary_pressed && ui.widget_state::<StripState>(strip_id(app)).pressed.is_none();
    if let Some((_, rect, explain)) = hit.as_ref().filter(|_| !dragging) {
        ui.set_cursor(CursorIcon::Text);
        if let Some(explain) = *explain {
            hint::show(ui, *rect, explain);
        }
    }
    // 離すときは帯の中ならどこでもよい (押した瞬間に前の欄が閉じて、箱が動いていることがある)。
    let inside = if pointer.primary_just_pressed { hit.is_some() } else { pos.is_some() };
    let click = ui.primary_click(strip_id(app), inside);
    if pointer.primary_just_pressed {
        // 押した瞬間に前の欄が閉じて本文が伸び縮みする。押した行は、書いた後の位置で覚える。空いた所だったなら、もう書いた行がある
        // ので開かない。
        let wrote_here = |target: &Target| wrote.filter(|w| w.0 == target.content);
        let pressed = hit.map(|(target, ..)| target).filter(|t| !(t.empty && wrote_here(t).is_some())).map(|mut target| {
            if let Some((_, wrote_at, delta)) = wrote_here(&target)
            {
                target.place = lyric_lines::after_write(target.place, wrote_at, delta);
            }
            target
        });
        ui.widget_state::<StripState>(strip_id(app)).pressed = pressed;
    }
    if pointer.primary_just_released
        && let Some(target) = ui.widget_state::<StripState>(strip_id(app)).pressed.take().filter(|_| click.clicked)
    {
        send(ui, LyricEvent::OpenEdit { clip: target.clip, place: target.place, caret: target.caret });
    }
}

/// `x` にある行 (後から描いた箱が上)。箱が無ければ、歌詞の無いクリップの空いた所。場所と、説明も返す。
fn target_at(ui: &mut Ui<'_, AppData>, x: f32, axis: Axis, clips: &[Shown<'_>], boxes: &[Vec<LineBox>]) -> Option<(Target, Rect, Option<&'static str>)> {
    let lane = axis.lane;
    for (c, boxes) in clips.iter().zip(boxes).rev() {
        let Some(b) = boxes.iter().rfind(|b| (b.x0..b.x1).contains(&x)) else { continue };
        let caret = b.caret(x, &mut |s| ui.measure_text(s, FONT_PX));
        let explain = match b.kind {
            RowKind::Missing => Some("歌うノートが足りません"),
            RowKind::Waiting => Some("VOICEVOX から漢字の読みが届くのを待っています"),
            RowKind::Extra => Some("歌詞が足りないノートです (「ら」で歌います)"),
            RowKind::Hidden => Some("クリップの外に隠れたノートの歌詞"),
            RowKind::Sung => None,
        };
        let target = Target { clip: c.key, content: c.clip.content_id, place: LinePlace::Line(b.line.start), caret: caret.saturating_sub(b.line.start), empty: false };
        return Some((target, Rect { x: b.x0, w: b.x1 - b.x0, ..lane }, explain));
    }
    clips.iter().find_map(|c| {
        let (start, end) = c.clip.content_window();
        let (x0, x1) = (axis.x(c.origin + start), axis.x(c.origin + end));
        if !(x0..x1).contains(&x) || !common::lyric_text::parse(&c.content.lyric_text).is_empty() {
            return None;
        }
        let place = if c.content.lyric_text.is_empty() { LinePlace::New(0) } else { LinePlace::Line(0) };
        let target = Target { clip: c.key, content: c.clip.content_id, place, caret: 0, empty: true };
        Some((target, Rect { x: x0, w: x1 - x0, ..lane }, Some("クリックで歌詞を入力")))
    })
}
