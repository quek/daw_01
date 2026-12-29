//! r.md #87 クリップランチャーの **session-only** な UI 状態。
//!
//! `AppData` のフィールドを 1 本 (`launcher`) に束ねてあるのは、
//! `AppData::new` が実コード 300 行 budget (不変条件 9) の天井に張り付いていて
//! フィールドを 1 個ずつ増やすと初期化行だけで超えるため。 まとまりとしても
//! 「ランチャーの一時状態」 で 1 つなので、束ねる方が読みやすい。
//!
//! ここに置いてよいのは **保存しないもの**だけ:
//! - 曲の中身 (列 / セル / 主導権 / ローンチ設定) は `Song`
//! - 見方の都合 (帯の幅 / 列幅 / 横スクロール / レイアウト) は `UiPrefs` + `ViewState`
//! - 走行中の位置 (いま鳴っているセル) は engine が atomic で publish する
//!   (計画書 §1.4 — `Song` にも ここにも 持たない)

use crate::event_launcher::{LauncherPane, LauncherRow};

/// キーボード操作の起点になるセル位置。 **空セルにも置ける**ので id ではなく
/// 「行 + 表示順の列 index」 で持つ (矢印で空きプレースホルダ列まで歩ける)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherFocus {
    pub row: LauncherRow,
    pub scene_index: usize,
}

/// ランチャーの一時 UI 状態。
#[derive(Debug, Default)]
pub struct LauncherUiState {
    /// 矢印 / `Enter` の起点になるセル位置 (= 選択の居場所。焦点と選択は 1 つ —
    /// `AppData::select_launcher_slot` が両方を一緒に書く)。セルを click したときと矢印で動かしたときに更新する。
    /// 空セルに居るときは選択集合が空で、焦点だけがそこに居る (両面とも選択と同じ枠を描く)。
    pub focus: Option<LauncherFocus>,
    /// 焦点を最後に置いた面。矢印キーの向きと、Shift+矢印の長方形を解く行の並びを決める
    /// ([`LauncherPane`])。
    pub focus_pane: LauncherPane,
    /// 矢印で焦点を動かした後、まだ焦点が見える位置までスクロールしていない面 (`[帯, Mixer の格子]`、
    /// `LauncherPane as usize`)。動かしたときに見えている面だけ立て、追った面が下ろす — いつも追わせると、焦点の外を
    /// 見ようとしてスクロールしても戻されてしまう。プロジェクトごとに持つので、タブを切り替えても別のプロジェクトの
    /// スクロールを動かさない。
    pub focus_reveal_pending: [bool; 2],
    /// ポインタが乗っているセル位置 (`[帯, Mixer の格子]`、`LauncherPane as usize`)。面ごとに、描いた面が自分の分だけを
    /// 毎フレーム書く (1 つを両方が書くと、乗っていない側が消してしまう)。読む口は [`Self::hovered`]。
    pub hover: [Option<LauncherFocus>; 2],
    /// ポインタがシーンの見出しの上か (面ごと。[`Self::hover`] と同じ書き方)。
    pub hover_scenes: [bool; 2],
    /// Learn 待ち。`Some` の間、次に届いたノート / CC を `target` へ bind する。
    ///
    /// bind 表そのものは `Song.midi_bindings` (パラメータもランチャーも 1 本)。
    /// ここに置くのは「いま Learn ボタンを押している」という一時状態だけ。
    pub learn_target: Option<common::model::BindingTarget>,
    /// engine が publish した**走行状態** (`(row_key, snapshot)`、`row_key` は
    /// `(track_id << 32) | lane_id`)。poller が 30Hz で丸ごと入れ替える。
    ///
    /// 冒頭の「走行中の位置はここにも持たない」に対する **唯一の例外で、例外に
    /// なっていない**理由: これは所有ではなく **engine が持つ事実の観測ミラー**で、
    /// 書き手は `on_launcher_rows_tick` 1 か所、保存も undo もしない
    /// (`ipc.metrics` / track peaks と同じ扱い)。`Song` に書くと
    /// フォローアクションのたびに `*` が立ち、書き出しの再現性も壊れる
    /// (計画書 §1.4)。
    pub running: Vec<(u64, common::audio_bridge::LauncherRowSnapshot)>,
    /// r.md #161: フォローアクションを全体で off にしているか (`false` = on、Live の Enable Follow Actions
    /// Globally)。**聴き方の都合**で Song に書かず、保存も undo もしない (`*` も立たない)。プロジェクトを開くと
    /// 常に on。書き込みと `AudioCommand::SetFollowActionsEnabled` の送信は
    /// `handler::follow_global::set_follow_actions_enabled` だけ。
    pub follow_actions_off: bool,
}

impl LauncherUiState {
    /// ポインタが乗っているセル位置と、その面。貼り付け先・全選択・矢印の対象・同じ中身の強調が読む。
    #[must_use]
    pub fn hovered(&self) -> Option<(LauncherPane, LauncherFocus)> {
        [LauncherPane::Band, LauncherPane::Mixer].into_iter().find_map(|p| Some((p, self.hover[p as usize]?)))
    }

    /// 面 `pane` のポインタ直下の状態が空か。
    #[must_use]
    pub(crate) fn pointer_is_clear(&self, pane: LauncherPane) -> bool {
        self.hover[pane as usize].is_none() && !self.hover_scenes[pane as usize]
    }

    /// 面 `pane` を描かない間、ポインタ直下の状態を空にする。
    pub(crate) fn clear_pointer(&mut self, pane: LauncherPane) {
        self.hover[pane as usize] = None;
        self.hover_scenes[pane as usize] = false;
    }

    /// **Song スコープの id を持つフィールドを全部落とす** (プロジェクトを開く /
    /// 保存版へ戻す / recovery 復元)。
    ///
    /// `focus` / `hover` (行 = `track_id` + `lane_id`)、`learn_target` (`track_id` / `scene_id` を内包)、
    /// `running` (行 key) はどれも **別プロジェクトでも「解決できてしまう」** —
    /// id はプロジェクトごとに 1 から採り直されるので、持ち越すと前の曲の番号が
    /// 新しい曲の別物を指す (Learn 待ちのまま曲を開き替えてパッドを叩くと、
    /// 新しい曲の無関係なセルに割り当てが書かれて `*` が立つ)。
    ///
    /// **捨てる口はこの 1 本**。ここを通せば、フィールドを足したときに
    /// `reset_song_scoped_state` 側を直し忘れても漏れない。
    pub fn reset_song_scoped(&mut self) {
        self.focus = None;
        self.hover = [None; 2];
        self.hover_scenes = [false; 2];
        self.learn_target = None;
        // engine は 30Hz で丸ごと入れ替えるが、次の tick までは前の曲の行を
        // 見せてしまう (グリッドが鳴ってもいないセルを光らせる)。
        self.running.clear();
    }
}
