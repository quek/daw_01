//! 歌詞の本文のイベント (`docs/plan_daw_screen_mv.md` P5 / P6)。
//!
//! [`AppEvent::Lyrics`](crate::event::AppEvent::Lyrics) が包む (「1 arm = 1 サブ enum」)。処理は
//! `handler/lyric_text.rs`。

use common::protocol::ProjectKey;

use crate::app::ClipKey;

#[derive(Debug, Clone, PartialEq)]
pub enum LyricEvent {
    /// 歌声クリップの歌詞の本文を置き換え、ノートへ流し込む (読みの分からない漢字は VOICEVOX に聞く)。
    SetClipText { clip: ClipKey, text: String },
    /// 歌詞タブで歌声トラックを選ぶ (トラックの選択を移す)。
    SelectTrack(u32),
    /// 字幕クリップ `clips` を歌詞の字幕にする (`Some(歌声トラック)`) / 本文の字幕に戻す (`None`)。
    SetSubtitleTrack { clips: Vec<ClipKey>, track: Option<u32> },
    /// VOICEVOX から漢字の読みが届いた `(漢字の並び, ひらがな)`。発注したタブへ配る。
    ReadingsLoaded { project: ProjectKey, readings: Vec<(String, String)> },
}

impl LyricEvent {
    #[must_use]
    pub fn project(&self) -> Option<ProjectKey> {
        match self {
            LyricEvent::ReadingsLoaded { project, .. } => Some(*project),
            LyricEvent::SetClipText { .. } | LyricEvent::SelectTrack(_) | LyricEvent::SetSubtitleTrack { .. } => None,
        }
    }
}
