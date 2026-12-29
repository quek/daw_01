//! 歌詞の本文のイベント (`docs/plan_daw_screen_mv.md` P5 / P6)。
//!
//! [`AppEvent::Lyrics`](crate::event::AppEvent::Lyrics) が包む (「1 arm = 1 サブ enum」)。処理は
//! `handler/lyric_text.rs`。

use common::lyric_lines::LinePlace;
use common::protocol::ProjectKey;

use crate::app::ClipKey;
use crate::handler::lyric_edit::LyricFinish;

#[derive(Debug, Clone, PartialEq)]
pub enum LyricEvent {
    /// 歌声クリップの歌詞の本文を置き換える (読みの分からない漢字は VOICEVOX に聞く)。
    SetClipText { clip: ClipKey, text: String },
    /// 歌詞の帯で、クリップ `clip` の行 `place` の欄を、カーソルを `caret` (行の中の byte) に置いて開く。
    OpenEdit { clip: ClipKey, place: LinePlace, caret: usize },
    /// 選んでいるノートの字の所にカーソルを置いて、歌詞の帯の欄を開く (`L`)。
    OpenEditAtSelection,
    /// 歌詞の帯の欄 `serial` で打っている文。
    Typed { serial: u64, text: String },
    /// 歌詞の帯の欄 `serial` を閉じる。
    FinishEdit { serial: u64, how: LyricFinish },
    /// 曲に書けるのを待っている字 `serial` をクリップ `clip` の帯で押して、続きを打ち始めた。
    Returned { clip: ClipKey, serial: u64 },
    /// 歌詞タブの、クリップ `clip` の行 `place` の欄 `key` で打っている文。
    SheetTyped { clip: ClipKey, key: u64, place: LinePlace, text: String },
    /// 歌詞タブの欄 `key` を抜けた。`write` なら、打った文を曲に書く (欄が自分で書いた・取り消したときは `false`)。
    SheetClosed { clip: ClipKey, key: u64, write: bool },
    /// 曲に書けるのを待っている字の行 `place` を歌詞タブの欄 `key` で押して、続きを打ち始めた。
    SheetReturned { clip: ClipKey, key: u64, place: LinePlace },
    /// クリップ `clip` の歌詞をいまは書けないので、欄を離れなかった (理由を出す)。
    Refused { clip: ClipKey },
    /// 曲に書けるのを待っている字のうち、最後に打ったものを捨てる (Esc)。
    DropWaiting,
    /// 字幕クリップ `clips` を歌詞の字幕にする (`Some(歌声トラック)`) / 本文の字幕に戻す (`None`)。
    SetSubtitleTrack { clips: Vec<ClipKey>, track: Option<u32> },
    /// VOICEVOX から漢字の読みが届いた `(漢字の並び, ひらがな)`。発注したタブへ配る。
    /// `queried` は聞いた全部 (読めなかったものを含む。問い合わせ中から外す)。`answered` = エンジンが応答した。
    ReadingsLoaded { project: ProjectKey, readings: Vec<(String, String)>, queried: Vec<String>, answered: bool },
}

impl LyricEvent {
    #[must_use]
    pub fn project(&self) -> Option<ProjectKey> {
        match self {
            LyricEvent::ReadingsLoaded { project, .. } => Some(*project),
            _ => None,
        }
    }
}
