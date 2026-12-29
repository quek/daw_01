//! handler::rescue — 画面側 (compositor) が落ちて event loop が終わったときに、未保存の曲の控えを書く。
//!
//! 終了シーケンス ([`crate::shutdown`]) は event loop の上で回るので、この終わり方では通らない。書くのは普段の autosave
//! ([`AppData::write_autosave`]) そのもので、次の起動ではクラッシュの後と同じ復旧の一覧 / 開いたときの確認に出る。

use std::time::{Duration, Instant};

use common::protocol::{AudioEvent, PluginEvent};

use crate::app::{AppEvent, PendingStateRequest};
use crate::handler::audio_rec::Leaving;
use crate::state::AppData;

/// plugin の state の応答と、録っていた音が書き終わるのを待つ上限。過ぎたら、今 Song にある中身 (state は最後に取り寄せた
/// もの) のまま書く。書き終わらなかった録音は、ファイルのまま残る。
const ANSWER_LIMIT: Duration = Duration::from_secs(2);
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
        // 捨てると答えたタブは、もう取りやめられない。
        self.drop_discarded_docs();
        // 途中だった「閉じる / 終了」を、state の応答で再開させない。
        self.clear_pending_guards();
        self.for_each_tab(|app| {
            app.end_param_recordings();
            app.stop_recording_before_closing(Leaving::EventLoopLost);
        });
        // 曲の編集だけの控えを先に出しておく (state を待つ間に打ち切られても残る)。
        self.autosave_unsaved_tabs();
        if self.refresh_before_exit(closing, start + ANSWER_LIMIT, next_event) {
            self.autosave_unsaved_tabs();
        }
        // 書けたかどうかは、書き手が path ごとにログへ出す。
        let writers_idle = crate::autosave_writer::writer().wait_idle_until(deadline);
        tracing::info!(writers_idle, elapsed_ms = start.elapsed().as_millis(), "rescued unsaved projects after losing the event loop");
    }

    /// 未保存の全タブの控えを書き始める。
    fn autosave_unsaved_tabs(&mut self) {
        self.for_each_tab(|app| {
            if app.has_unsaved_work() {
                app.write_autosave();
            }
        });
    }

    /// 録っていた音をクリップにし、全タブの plugin の state を取り直す。報告の無い変更も、閉じるときと同じ比較で未保存にする。何か変わりえたら `true`。
    /// 応答が来なかったタブは、未保存の印も state も今のまま (印だけ立てても、書けるのは古い state しか無い)。
    ///
    /// `closing` = 閉じる / 終了の確認の途中だった。確かめ終えたタブ (「保存しない」と答えたものを含む) は比べ直さない —
    /// 捨てた変更を未保存に戻してしまう。
    ///
    /// 書き出しの間も取り直す ([`Self::send_held_state_requests`])。
    fn refresh_before_exit(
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
            // 先に頼んでいた分も、ここから頼み直す (応答は、もう読まない event の列に残っているかもしれない)。
            app.cur.pipc.forget_state_request();
            app.enqueue_state_request(PendingStateRequest::UnreportedCheck);
            app.send_held_state_requests();
        });
        let mut changed = false;
        let mut host_alive = true;
        while self.any_tab_mut(|app| {
            (host_alive && !app.cur.pipc.pending_state_queue.is_empty()) || app.cur.recording.is_unsettled()
        }) {
            match next_event(deadline.saturating_duration_since(Instant::now())) {
                Some(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries })) => {
                    self.with_project(project, |app| {
                        app.on_all_states_from_child(request, entries);
                        app.send_held_state_requests();
                    });
                    changed = true;
                }
                Some(AppEvent::Plugin(PluginEvent::PluginStateChanged { device })) => {
                    self.with_project(device.project, |app| app.on_plugin_state_changed(device.device_id));
                    changed = true;
                }
                Some(AppEvent::Audio(AudioEvent::AudioTakesFinished { project, result })) => {
                    self.with_project(project, |app| {
                        app.handle_audio_takes_finished(*result);
                        // 焼き込みの間で預かりになったら、焼き込みをやめて置く。
                        app.stop_recording_before_closing(Leaving::EventLoopLost);
                    });
                    changed = true;
                }
                Some(AppEvent::Audio(AudioEvent::AudioTakeProgress { project, progress })) => {
                    self.with_project(project, |app| app.handle_audio_take_progress(*progress));
                }
                Some(AppEvent::Audio(AudioEvent::CellTakeProgress { project, progress })) => {
                    self.with_project(project, |app| app.on_cell_take_progress(*progress));
                }
                Some(AppEvent::Audio(AudioEvent::CellTakeFinished { project, result })) => {
                    self.with_project(project, |app| {
                        app.on_cell_take_finished(*result);
                        app.stop_recording_before_closing(Leaving::EventLoopLost);
                    });
                    changed = true;
                }
                Some(AppEvent::Audio(AudioEvent::ChildDisconnected)) => {
                    let _ = self.salvage_recordings_of_lost_engine();
                    changed = true;
                }
                Some(AppEvent::Plugin(PluginEvent::ChildDisconnected)) => {
                    tracing::warn!("no plugin state before exiting; keeping the last one in the song");
                    host_alive = false;
                }
                None => {
                    tracing::warn!("gave up waiting for the plugin states and recordings before exiting");
                    self.for_each_tab(Self::salvage_cell_takes);
                    changed = true;
                    break;
                }
                Some(_) => {}
            }
        }
        changed
    }

    /// 書き出しの間だからと置いてある往復を始める。応答を捨てる gate (`dispatch_app_event`) は走っている描画を守るための
    /// もので、終わり際のここは通らず、描画ももう使わない。
    fn send_held_state_requests(&mut self) {
        while self.cur.pipc.holds_state_request() {
            self.send_front_state_request();
        }
    }
}
