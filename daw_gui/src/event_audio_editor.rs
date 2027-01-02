//! オーディオエディタの **範囲** の操作のイベント ([`AppEvent::AudioEditor`](crate::event::AppEvent::AudioEditor) の中身、
//! `docs/plan_range_selection.md` §8.1)。処理は `handler::audio_range`。

use common::model::TakeEdge;

/// 対象はどれも、開いているクリップの選択範囲。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioEditorEvent {
    /// 波形の上のドラッグ: 中身の拍 `start..end` を選ぶ (見えている所まで。幅が無ければ選択を外す)。Undo 対象外。
    SelectRange { start: f64, end: f64 },
    /// 片の `Ctrl`+クリック: 範囲を、その片まで (外接に) 広げる。Undo 対象外。
    ExtendTo { event_idx: usize },
    /// 片の帯のドラッグ: 範囲の音を `delta_beats` 拍動かす。`copy` なら元を残して写しを置く。
    Move { delta_beats: f64, copy: bool },
    /// 端の `Shift`+ドラッグ: 範囲の端 `edge` を `delta_beats` 拍動かして、範囲の音を伸縮する (反対の端は動かない)。
    Stretch { edge: TakeEdge, delta_beats: f64 },
    /// 範囲の音を逆再生にする。全部が逆再生なら元に戻す。
    ToggleReversed,
}

impl AudioEditorEvent {
    /// 編集履歴のラベル (`AppEvent::undo_label` から委譲される)。
    #[must_use]
    pub fn undo_label(&self) -> &'static str {
        match self {
            Self::SelectRange { .. } | Self::ExtendTo { .. } | Self::Move { copy: false, .. } => "オーディオイベント移動",
            Self::Move { copy: true, .. } => "オーディオイベント複製",
            Self::Stretch { .. } => "オーディオイベント伸縮",
            Self::ToggleReversed => "逆再生",
        }
    }
}
