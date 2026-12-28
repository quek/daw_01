//! handler::rescue — 画面側 (compositor) が落ちて event loop が終わったときに、未保存の曲の控えを書く。
//!
//! 終了シーケンス ([`crate::shutdown`]) は event loop の上で回るので、この終わり方では通らない。書くのは普段の autosave
//! ([`AppData::write_autosave`]) そのもので、次の起動ではクラッシュの後と同じ復旧の一覧 / 開いたときの確認に出る。

use std::time::{Duration, Instant};

use common::protocol::PluginEvent;

use crate::app::{AppEvent, PendingStateRequest};
use crate::state::AppData;

/// plugin の state の応答を待つ上限。過ぎたら、今 Song にある state (最後に取り寄せたもの) のまま書く。
const STATE_LIMIT: Duration = Duration::from_secs(2);
/// 控えを書き終えるのを待つ上限 (state を待つ時間を含む)。過ぎても、公開は rename なので前の控えは壊れない。
/// 先に頼まれていた保存 (待ち行列の `Save`) はこのスレッドで書き切るので、この上限の外 — 呼び出し側が
/// [`crate::session_end::arm_backstop`] で打ち切る。
pub const RESCUE_LIMIT: Duration = Duration::from_secs(4);

impl AppData {
    /// 未保存の全タブの控えを書き、書き終わるまで待つ (上限 [`RESCUE_LIMIT`])。`next_event` = 渡した時間まで次の event を待つ口
    /// (event loop はもう回っていない)。
    ///
    /// 終了シーケンスに入った後なら何もしない: 残すタブは書き終えていて、残りは保存したか、捨てると答えたもの。
    pub fn rescue_unsaved_docs(&mut self, next_event: impl FnMut(Duration) -> Option<AppEvent>) {
        if self.shutdown.is_shutting_down() {
            return;
        }
        let start = Instant::now();
        let deadline = start + RESCUE_LIMIT;
        let closing = self.any_tab_mut(|app| !app.save_guard_idle());
        // 途中だった「閉じる / 終了」を、state の応答で再開させない。
        self.clear_pending_guards();
        self.for_each_tab(Self::end_param_recordings);
        // 曲の編集だけの控えを先に出しておく (state を待つ間に打ち切られても残る)。
        self.autosave_unsaved_tabs(deadline);
        if self.refresh_plugin_states(closing, start + STATE_LIMIT, next_event) {
            self.autosave_unsaved_tabs(deadline);
        }
        // 書けたかどうかは、書き手が path ごとにログへ出す。
        let writers_idle = crate::autosave_writer::writer().wait_idle_until(deadline);
        tracing::info!(writers_idle, elapsed_ms = start.elapsed().as_millis(), "rescued unsaved projects after losing the event loop");
    }

    /// 未保存の全タブの控えを書き始める。先に出ていた autosave と同じ path には重ねて書けないので、それを待ってから。
    fn autosave_unsaved_tabs(&mut self, deadline: Instant) {
        crate::autosave_writer::writer().wait_idle_until(deadline);
        self.for_each_tab(|app| {
            if app.cur.song_doc.is_dirty() {
                app.write_autosave();
            }
        });
    }

    /// 全タブの plugin の state を取り直す。報告の無い変更も、閉じるときと同じ比較で未保存にする。何か変わりえたら `true`。
    /// 応答が来なかったタブは、未保存の印も state も今のまま (印だけ立てても、書けるのは古い state しか無い)。
    ///
    /// `closing` = 閉じる / 終了の確認の途中だった。確かめ終えたタブ (「保存しない」と答えたものを含む) は比べ直さない —
    /// 捨てた変更を未保存に戻してしまう。
    ///
    /// 書き出しの間も取り直す: 応答を捨てる gate (`dispatch_app_event`) は走っている描画を守るためのもので、描画はもう使わない。
    fn refresh_plugin_states(
        &mut self,
        closing: bool,
        deadline: Instant,
        mut next_event: impl FnMut(Duration) -> Option<AppEvent>,
    ) -> bool {
        self.for_each_tab(|app| {
            let settled = closing && app.cur.pipc.unreported_check_passed && !app.cur.song_doc.is_dirty();
            if settled || app.ipc.plugin_tx.is_none() || !app.song_has_plugin() {
                return;
            }
            // 先頭の要求の応答は、書き出しの間なら gate が捨てているので送り直す。
            if !app.cur.pipc.pending_state_queue.is_empty() {
                app.dispatch_front_state_request();
            }
            app.enqueue_state_request(PendingStateRequest::UnreportedCheck);
        });
        let mut changed = false;
        while self.any_tab_mut(|app| !app.cur.pipc.pending_state_queue.is_empty()) {
            match next_event(deadline.saturating_duration_since(Instant::now())) {
                Some(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries })) => {
                    self.with_project(project, |app| app.on_all_states_from_child(request, entries));
                    changed = true;
                }
                Some(AppEvent::Plugin(PluginEvent::PluginStateChanged { device })) => {
                    self.with_project(device.project, |app| app.on_plugin_state_changed(device.device_id));
                    changed = true;
                }
                Some(AppEvent::Plugin(PluginEvent::ChildDisconnected)) | None => {
                    tracing::warn!("no plugin state before exiting; keeping the last one in the song");
                    break;
                }
                Some(_) => {}
            }
        }
        changed
    }
}
