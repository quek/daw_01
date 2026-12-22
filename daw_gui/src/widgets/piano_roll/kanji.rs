//! 歌詞の本文の漢字をノートの上に添える (`docs/plan_daw_screen_mv.md` P6)。ノートの中のかなは今までどおり
//! (`draw::draw_lyrics`)、その上に「漢字 (読み)」を、その漢字の読みが流れた最初から最後のノートの幅で描く。
//! 対応は `common::lyric_text::align` (歌詞タブ / 流し込みと同じ)。

use std::collections::HashMap;

use common::lyric_text::UnitKind;
use common::model::ClipContent;
use daw_ui_renderer::{GlyphArea, Rect};

use super::{Note, NoteId, PianoRollStyle, PianoRollView, note_to_rect};
use crate::app::{AppData, ClipKey};

/// 1 つの漢字のかたまり: 読みが流れた最初と最後のノート (piano_roll の packed id) と、添える文字。
#[derive(Debug, Clone)]
pub(super) struct KanjiLabel {
    first: NoteId,
    last: NoteId,
    text: std::sync::Arc<str>,
}

/// 表示中のクリップ `shown` の本文から、漢字のかたまりごとの添え字を作る (本文が無いクリップは無し)。
pub(super) fn kanji_labels(app: &AppData, shown: &[ClipKey]) -> Vec<KanjiLabel> {
    let song = app.cur.song_doc.song();
    let mut out = Vec::new();
    for (slot, key) in shown.iter().enumerate() {
        let Some(ClipContent::Midi(c)) = song.clip_by_key(*key).and_then(|k| song.clip_contents.get(&k.content_id)) else {
            continue;
        };
        if c.lyric_text.is_empty() {
            continue;
        }
        let index_of: HashMap<u32, usize> = c.notes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
        let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        let lines = common::lyric_text::parse(&c.lyric_text);
        // (行, かたまり) ごとに、そのモーラを受けたノートの最初と最後。
        let mut spans: Vec<((usize, usize), NoteId, NoteId)> = Vec::new();
        for &(note_id, s) in &al.pairs {
            let (Some(slot_info), Some(&idx)) = (al.slots.get(s), index_of.get(&note_id)) else { continue };
            let unit = (slot_info.line, slot_info.unit);
            let is_kanji = lines.get(unit.0).and_then(|l| l.units.get(unit.1)).is_some_and(|u| u.kind == UnitKind::Kanji);
            if !is_kanji {
                continue;
            }
            let packed = AppData::pack_note_id(slot, idx);
            match spans.last_mut() {
                Some((u, _, last)) if *u == unit => *last = packed,
                _ => spans.push((unit, packed, packed)),
            }
        }
        for ((li, ui), first, last) in spans {
            let Some(u) = lines.get(li).and_then(|l| l.units.get(ui)) else { continue };
            let reading = common::lyric_text::unit_morae(&c.lyric_text, u, &c.lyric_readings).map(|m| m.concat()).unwrap_or_default();
            out.push(KanjiLabel { first, last, text: format!("{}({reading})", &c.lyric_text[u.base.clone()]).into() });
        }
    }
    out
}

/// 添え字をノートの上端の上に描く (ノートが見えていなければ描かない)。
pub(super) fn draw_kanji<M: ?Sized + 'static>(
    hctx: &mut daw_ui_core::widgets::heavy::HeavyCtx<'_, '_, M>,
    labels: &[KanjiLabel],
    visible: &[Note],
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
) {
    if labels.is_empty() {
        return;
    }
    let color = hctx.palette().text;
    let font_size = style.lyric_font_px.min(11.0);
    let rect_of = |id: NoteId| visible.iter().find(|n| n.id == id).map(|n| note_to_rect(n, view, grid));
    for l in labels {
        let (Some(a), Some(b)) = (rect_of(l.first), rect_of(l.last)) else { continue };
        let top = a.y - font_size * 1.25;
        if top < grid.y {
            continue;
        }
        let right = (b.x + b.w).max(a.x + font_size * 2.0).min(grid.x + grid.w);
        let left = a.x.max(grid.x);
        if right <= left {
            continue;
        }
        let clip = Rect { x: left, y: top, w: right - left, h: font_size * 1.2 };
        hctx.push_text(GlyphArea {
            text: std::sync::Arc::clone(&l.text),
            left,
            top,
            font_size,
            line_height: font_size * 1.1,
            color,
            clip_rect: Some(clip),
            ..GlyphArea::default()
        });
    }
}
