//! handler::view_follow — 再生追従スクロール (Alt+F の Off / Scroll / Page)。
//!
//! 追従方式は 1 つ (`ViewState.arrange_follow`) で、アレンジとエディタの段のクリップのエディタ
//! (Piano Roll / Audio Editor / Automation Editor) の両方が従う (Cubase / Logic の Auto-Scroll と同じく、
//! 面ごとに別の設定は持たない)。動かすのは再生中の tick ([`AppData::follow_playhead`]) だけで、
//! 再生中にユーザーがどちらかの面を手でスクロール / ズームすると追従が Off に落ちる
//! ([`AppData::cancel_follow_on_manual_view_change`])。追従が view を書くときはその口を通らないので、
//! 自分で Off に落ちることはない。

use common::model::FollowMode;

use crate::state::AppData;

impl AppData {
    /// 追従方式の status_message 用ラベル (Alt+F / ドロップダウンの可視フィードバック)。
    pub(crate) fn follow_mode_label(mode: FollowMode) -> &'static str {
        match mode {
            FollowMode::Off => "追従スクロール: OFF",
            FollowMode::Scroll => "追従スクロール: 連続",
            FollowMode::Page => "追従スクロール: ページめくり",
        }
    }

    /// 再生追従スクロールの新しい左端拍を計算する純関数 (テスト可能)。
    /// `scroll` は現在の左端拍、 `visible_beats` は可視拍数、 `playhead` は現在の再生位置
    /// `floor` は左端の限り (どれも同じ軸の拍)。 view を動かす必要が無ければ `None`。
    ///
    /// - `Page`: プレイヘッドが可視範囲 `[scroll, scroll+visible)` の外 (右端到達 or
    ///   逆方向シーク / ループ折返し) なら、 プレイヘッドが左端に来るようページめくり。
    ///   範囲内なら据え置き (= Ableton "Page" の「据え置き + 1 ページジャンプ」)。
    /// - `Scroll`: プレイヘッドを画面中央に固定 (`scroll = playhead - visible/2`、
    ///   頭の付近は `floor` で頭打ち)。 微小変化は無視して無駄な再描画を避ける。
    /// - `Off`: 常に `None`。
    pub(crate) fn follow_scroll_beat(
        mode: FollowMode,
        playhead: f64,
        scroll: f64,
        visible_beats: f64,
        floor: f64,
    ) -> Option<f64> {
        if visible_beats <= 0.0 {
            return None;
        }
        match mode {
            FollowMode::Off => None,
            FollowMode::Page => {
                let right = scroll + visible_beats;
                (playhead >= right || playhead < scroll).then(|| playhead.max(floor))
            }
            FollowMode::Scroll => {
                let target = (playhead - visible_beats * 0.5).max(floor);
                // 1/1000 拍未満の揺れでは動かさない (毎 tick の無駄な scroll 更新を避ける)。
                ((target - scroll).abs() > 1e-3).then_some(target)
            }
        }
    }

    /// 追従方式を直接設定する (トランスポートのドロップダウン)。
    pub(crate) fn set_arrange_follow(&mut self, mode: FollowMode) {
        self.cur.view.look.arrange_follow = mode;
        self.ui_ephemeral.status_message = Self::follow_mode_label(mode).into();
    }

    /// `Alt+F`: 追従方式を `Off → Scroll → Page → Off` と循環する。
    pub(crate) fn cycle_arrange_follow(&mut self) {
        let next = match self.cur.view.look.arrange_follow {
            FollowMode::Off => FollowMode::Scroll,
            FollowMode::Scroll => FollowMode::Page,
            FollowMode::Page => FollowMode::Off,
        };
        self.set_arrange_follow(next);
    }

    /// 再生中にユーザーが手動でアレンジ / クリップのエディタの view を動かしたら追従を解除する
    /// (ユーザー選択: 手動スクロール / ズームで Follow OFF)。 停止中は no-op
    /// (追従は再生中のみ作用するので、 停止中の view 操作で状態を変える必要がない。
    /// これで「停止中にスクロール → 再生で追従再開」 が成立する)。
    pub(crate) fn cancel_follow_on_manual_view_change(&mut self) {
        if self.cur.transport.is_playing {
            self.cur.view.look.arrange_follow = FollowMode::Off;
        }
    }

    /// tick ごとの追従。playhead を反映した直後に呼ぶ。ドラッグ中の面は一時停止する
    /// (端オートスクロールと綱引きにならないため。離せばそのまま追従が続く)。
    pub(crate) fn follow_playhead(&mut self) {
        let mode = self.cur.view.look.arrange_follow;
        if !self.cur.transport.is_playing || mode == FollowMode::Off || self.camera_drives_screen() {
            return;
        }
        if !self.cur.peph.arrange_drag_active
            && let Some(ph) = self.cur.transport.playhead_beat
        {
            let visible = self.arrange_visible_beats();
            if let Some(new_scroll) =
                Self::follow_scroll_beat(mode, ph, self.cur.view.look.arrange_scroll_beat, visible, 0.0)
            {
                self.cur.view.look.arrange_scroll_beat = new_scroll;
            }
        }
        self.follow_clip_editor_if_shown(mode);
    }

    /// クリップのエディタが見えていて、その中をドラッグしているか歌詞の帯で打っているのでなければ追従させる。
    pub(crate) fn follow_clip_editor_if_shown(&mut self, mode: FollowMode) {
        let held = self.cur.peph.clip_editor_drag_active || self.cur.peph.lyric_strip.edit.as_ref().is_some_and(|e| !e.is_left());
        if self.cur.view.look.panels.clip_editor_shown() && !held {
            self.follow_clip_editor(mode);
        }
    }

    /// エディタの段のクリップのエディタを追従させる。どれも「クリップの窓の中の拍」で view を持つので、
    /// playhead をその軸へ写して [`follow_in_window`] に渡し、結果を各エディタの setter で書く
    /// (窓への clamp は setter / 読み出し側が持つ)。
    fn follow_clip_editor(&mut self, mode: FollowMode) {
        if let Some(key) = self.automation_editor_target() {
            // 窓ローカル拍 (クリップの頭 = 0)。
            let Some((start, len, clip_len)) = self.automation_editor_view(key) else { return };
            let Some(clip_start) = self
                .cur.song_doc
                .song()
                .automation_lane_by_key(key.track, key.lane)
                .and_then(|l| l.clip_by_id(key.clip))
                .map(|c| c.start_beat)
            else {
                return;
            };
            let Some(ph) = self.automation_editor_playhead_beat(key) else { return };
            if let Some(new_start) = follow_in_window(mode, ph - clip_start, start, len, (0.0, clip_len)) {
                self.set_automation_editor_view(key, new_start, len);
            }
        } else if let Some(target) = self.cur.peph.audio_editor_clip {
            // content-local 拍。窓は `[content_offset, +length)`。
            let Some(clip) = self.clip_at(target) else { return };
            let (start, len) = self.audio_editor_view(clip);
            let window = clip.content_window();
            let Some(ph) = self.editor_playhead_beat(target).map(|b| clip.song_to_content_beat(b)) else { return };
            if let Some(new_start) = follow_in_window(mode, ph, start, len, window) {
                self.set_audio_editor_scroll(new_start);
            }
        } else if let Some((ph, start, len, window)) = self.piano_roll_follow_frame()
            && let Some(new_start) = follow_in_window(mode, ph, start, len, window)
        {
            #[allow(clippy::cast_possible_truncation)]
            self.set_piano_roll_scroll(new_start as f32);
        }
    }

    /// ピアノロールの `(playhead, 左端, 可視幅, 窓)`。拍はすべて `scroll_beat` の軸
    /// ([`AppData::pianoroll_origin_in`] からの拍)。窓は表示中のクリップ全部を覆う範囲。
    fn piano_roll_follow_frame(&self) -> Option<(f64, f64, f64, (f64, f64))> {
        let shown = self.shown_pianoroll_clips();
        let target = self.pianoroll_target_in(&shown)?;
        let grid_w = self.cur.peph.last_pianoroll_grid_size.0;
        if grid_w <= 0.0 {
            return None; // まだ一度も描かれていない。
        }
        let pr = self.piano_roll_view_state();
        let origin = self.pianoroll_origin_in(&shown);
        let (lo, hi) = self.pianoroll_window_in(&shown);
        Some((
            self.pianoroll_playhead_beat(target)? - origin,
            f64::from(pr.scroll_beat),
            f64::from(grid_w / pr.zoom_x.max(4.0)),
            (lo - origin, hi - origin),
        ))
    }
}

/// クリップのエディタの追従 1 回分。全体が見えている (動かす余地が無い) か、playhead がクリップの窓
/// `[lo, hi]` の外なら動かさない (窓の外では見せるものが無く、端に張り付いた view を毎 tick 書き直す
/// だけになる)。それ以外は、窓の頭を左の限りにした [`AppData::follow_scroll_beat`]。
fn follow_in_window(mode: FollowMode, playhead: f64, start: f64, len: f64, window: (f64, f64)) -> Option<f64> {
    let all_visible = start <= window.0 && start + len >= window.1;
    if all_visible || !(window.0..=window.1).contains(&playhead) {
        return None;
    }
    AppData::follow_scroll_beat(mode, playhead, start, len, window.0)
}
