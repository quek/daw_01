//! handler::launcher_cell_loop — ランチャーのセル (トラック行) の**ループ範囲**。
//!
//! セルのループ = クリップの窓 `[content_offset_beats, +length_beats)`。書き換える口は 2 つ:
//! ピアノロールのルーラーの帯 ([`AppData::set_cell_loop`]) と、ノートを外に置いたときの自動の
//! 伸長 ([`common::model::Song::land_notes`]、アレンジのクリップと同じ決まり)。選択したセルの長さの一括変更は
//! `launcher_cells::set_cell_length`。
use common::model::{ClipKey, Note};

use crate::state::AppData;

/// 拍の比較の許容差 (動いていないとみなす差)。
const EPS: f64 = 1e-6;

impl AppData {
    /// セルのループ範囲を content-local 拍で書く (`SetCellLoop`)。ノートは content の中で動かない。
    /// セル以外・短すぎる範囲・変わらない範囲は何もしない (undo step も積まない)。
    pub fn set_cell_loop(&mut self, key: ClipKey, start: f64, end: f64) {
        let len = end - start;
        if !start.is_finite() || !len.is_finite() || len < common::model::MIN_CLIP_LEN_BEATS {
            return;
        }
        self.edit_song_checked(|song| {
            if !song.is_session_clip(key) {
                return false;
            }
            let same = |(a, b): (f64, f64)| (a - start).abs() <= EPS && (b - end).abs() <= EPS;
            if song.clip_by_key(key).is_none_or(|c| same(c.content_window())) {
                return false;
            }
            song.trim_clip(key, |clip| (clip.content_offset_beats, clip.length_beats) = (start, len))
        });
    }

    /// クリップ `key` が見せているノート (クリップが無ければ空)。
    pub(super) fn notes_of(&self, key: ClipKey) -> &[Note] {
        let song = self.cur.song_doc.song();
        song.clip_by_key(key).map_or(&[], |c| song.clip_notes(c))
    }
}
