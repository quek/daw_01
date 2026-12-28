//! 歌詞の本文の漢字をノートの上に添える (`docs/plan_daw_screen_mv.md` P6)。ノートの中のかなは今までどおり
//! (`draw::draw_lyrics`)、その上に「漢字 (読み)」を、その漢字の読みが流れた最初から最後のノートの幅で描く。
//! 対応は `common::lyric_text::align` (歌詞タブ / 流し込みと同じ)。

use std::collections::HashMap;

use common::lyric_text::UnitKind;
use common::model::ClipContent;
use daw_ui_renderer::{GlyphArea, Rect};

use super::{Note, PianoRollStyle, PianoRollView, note_to_rect};
use crate::app::{AppData, ClipKey, NoteKey};

/// 1 つの漢字のかたまり: 読みが流れた最初と最後のノートと、添える文字。
#[derive(Debug, Clone)]
pub(super) struct KanjiLabel {
    first: NoteKey,
    last: NoteKey,
    text: std::sync::Arc<str>,
}

/// 表示中のクリップ `shown` の本文から、漢字のかたまりごとの添え字を作る (本文が無いクリップは無し)。
pub(super) fn kanji_labels(app: &AppData, shown: &[ClipKey]) -> Vec<KanjiLabel> {
    let song = app.cur.song_doc.song();
    let mut out = Vec::new();
    for &clip in shown {
        let Some(ClipContent::Midi(c)) = song.content_by_key(clip) else { continue };
        if c.lyric_text.is_empty() {
            continue;
        }
        let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        for ((li, ui), ids) in al.unit_notes() {
            let Some(u) = al.unit(li, ui).filter(|u| u.kind == UnitKind::Kanji) else { continue };
            let (Some(&first), Some(&last)) = (ids.first(), ids.last()) else { continue };
            let reading = common::lyric_text::unit_morae(&c.lyric_text, u, &c.lyric_readings).map(|m| m.concat()).unwrap_or_default();
            let text = format!("{}({reading})", &c.lyric_text[u.base.clone()]).into();
            out.push(KanjiLabel { first: NoteKey { clip, note: first }, last: NoteKey { clip, note: last }, text });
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
    let by_id: HashMap<NoteKey, &Note> = visible.iter().map(|n| (n.id, n)).collect();
    let rect_of = |id: NoteKey| by_id.get(&id).map(|n| note_to_rect(n, view, grid));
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
