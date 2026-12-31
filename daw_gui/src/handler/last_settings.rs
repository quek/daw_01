//! handler::last_settings — plugin host から今の設定を受け取れないときの後始末。
//!
//! 保存・閉じる前の比較・削除などは、先に plugin の設定を取り寄せる (`RequestAllStates` の往復)。返事が来ないまま待ち続けると
//! 保存も終了もできなくなるので、諦めて、待っていた保存は最後に受け取った設定で書く。決めるのは次の 2 か所だけ:
//! - **諦めてよいか** = [`AppData::settings_unreachable`]。時間切れも切断も、頼む前に居ないと分かった場合も、ここを通る。
//!   返事を受け取れない間 (書き出し / 解析) は頼まないので、こちらの都合を「答えない」と数えることは無い
//!   ([`AppData::dispatch_front_state_request`])。
//! - **古い設定で書いた事実** = [`OldSettings`]。画面の知らせ・未保存の印・終了してよいか・次の起動の知らせは、これから作る。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::protocol::SlotState;

use crate::app_types::{DirtyGuardAction, PendingStateRequest};
use crate::handler::plugin_dirty::{PluginStateDigest, SavedPluginState, missed_devices, unanswered_devices};
use crate::state::{AppData, ProjectState};

/// 返事を待つ長さ。plugin の `state_save` はふつう 1 秒未満で、host の main thread が別の重い操作 (エディタを開くなど) で
/// 詰まっても数秒。これを超えるのは実質、固まったときだけ。
const ANSWER_LIMIT: Duration = Duration::from_secs(30);

/// 知らせに名前を並べる plugin の数 (ステータスバーは 1 行)。
const NAMES_SHOWN: usize = 3;

/// 今の設定を受け取れない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoAnswer {
    /// 返事を受け取れる状態で頼んで、[`ANSWER_LIMIT`] の間答えない。`process()` から戻らない物があると、ほかの物だけが答えたときも。
    TimedOut,
    /// plugin host が居ない。
    HostGone,
    /// host が落ちて、受け取っていなかった変更を失った。起こし直した今の host は、最後に受け取った設定から始めている。
    Lost,
}

/// 最新でないかもしれない設定で保存した。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OldSettings {
    song: String,
    /// 設定が古いかもしれない plugin の名前 (変えたと分かっている物が先)。
    plugins: Vec<String>,
    why: NoAnswer,
}

impl OldSettings {
    pub(crate) fn new(path: &Path, plugins: Vec<String>, why: NoAnswer) -> Self {
        let song = path.file_stem().unwrap_or(Path::new("Untitled").as_os_str()).to_string_lossy().into_owned();
        Self { song, plugins, why }
    }

    /// 待っても、開いたままにしても、これより新しい設定は受け取れないか。
    pub(crate) fn is_final(&self) -> bool {
        self.why != NoAnswer::TimedOut
    }

    /// 答えない plugin があるので、その設定を聞けていない。
    pub(crate) fn is_unanswered(&self) -> bool {
        self.why != NoAnswer::Lost
    }

    fn names(&self) -> String {
        let shown = self.plugins.iter().take(NAMES_SHOWN).map(String::as_str).collect::<Vec<_>>().join("、");
        match self.plugins.len().saturating_sub(NAMES_SHOWN) {
            0 => shown,
            more => format!("{shown} ほか {more} 件"),
        }
    }

    /// 書いた直後の画面の知らせ。
    pub(crate) fn on_screen(&self) -> String {
        let why = match self.why {
            NoAnswer::TimedOut => "プラグインが応答しないので",
            NoAnswer::HostGone => "プラグインが止まっているので",
            NoAnswer::Lost => return format!("{}: プラグインが落ちる直前の変更は、保存に入っていないかもしれません", self.names()),
        };
        let names = if self.plugins.is_empty() { String::new() } else { format!(": {}", self.names()) };
        format!("{why}、最後に受け取った設定で保存しました{names}")
    }

    /// 次の起動の知らせ。長いと画面の端で切れるので、名前を先に出す。
    pub(crate) fn on_next_launch(&self) -> String {
        let why = match self.why {
            NoAnswer::TimedOut => "応答しなかったので",
            NoAnswer::HostGone => "止まっていたので",
            NoAnswer::Lost => {
                return format!("{} (「{}」): プラグインが落ちる直前の変更は、保存に入っていないかもしれません", self.names(), self.song);
            }
        };
        let names = if self.plugins.is_empty() { String::new() } else { format!("{} ", self.names()) };
        format!("{names}(「{}」): 前回の終了のときにプラグインが{why}、最後に受け取った設定で保存してあります", self.song)
    }
}

/// 往復を諦めるまでに分かったこと。
pub(crate) struct GivenUp {
    why: NoAnswer,
    /// 途中まで届いた設定。
    states: Vec<SlotState>,
    /// 曲の plugin のうち、今の設定が分からない物。
    pub(crate) missed: HashSet<u64>,
}

impl GivenUp {
    pub(crate) fn states(&self) -> &[SlotState] {
        &self.states
    }
}

impl AppData {
    /// このタブの plugin の今の設定を、もう受け取れないか。**古い設定で保存してよいのは、これが `Some` のときだけ。**
    fn settings_unreachable(&self, now: Instant) -> Option<NoAnswer> {
        if self.ipc.plugin_tx.is_none() {
            return Some(NoAnswer::HostGone);
        }
        (self.answer_time_left(now) == Some(Duration::ZERO)).then_some(NoAnswer::TimedOut)
    }

    /// 返事を諦めるまで。`None` = 待っていないか、書き出しの間で、返事をこちらが捨てる。
    pub(crate) fn answer_time_left(&self, now: Instant) -> Option<Duration> {
        if self.export_or_analysis_busy() {
            return None;
        }
        // 固まっていると分かっていれば、頼んでから待ち直さない。名指しの後すぐには諦めない: 重い読み込みなどは戻ることがあり、
        // main thread は 1 本なので、諦めると答えられるはずのほかの plugin の新しい設定まで失う。
        let stuck = self.ipc.stuck_plugin.as_ref().map(|stuck| stuck.since);
        let since = stuck.into_iter().chain(self.cur.pipc.state_request_sent_at).min()?;
        Some(ANSWER_LIMIT.saturating_sub(now.saturating_duration_since(since)))
    }

    /// 今の設定をもう受け取れなければ、このタブの往復を諦めて後始末する。戻り値 = 諦めたか。
    ///
    /// 待ち行列を空にしないと、以後の保存も終了も始まらない ([`Self::enqueue_state_request`] は空のときだけ頼む)。待っていた
    /// 保存は最後に受け取った設定で書く。往復を待っていた「閉じる / 終了」は、今の未保存の状態で確認をやり直す (r.md #61)。
    pub(crate) fn give_up_on_states(&mut self, now: Instant) -> bool {
        let Some(why) = self.settings_unreachable(now) else { return false };
        let waiting = &self.cur.pipc.pending_state_queue;
        if !waiting.is_empty() {
            tracing::error!(?why, requests = waiting.len(), "giving up on a plugin-state round-trip");
        }
        // 保存と復元は、自分の知らせを出す。閉じる前の比較は、確認を出して続く。
        let cancels = |r: &PendingStateRequest| {
            use PendingStateRequest::{RestoreRecovery, Save, UnreportedCheck};
            !r.is_background() && !matches!(r, Save { .. } | RestoreRecovery(_) | UnreportedCheck)
        };
        let cancelled = waiting.iter().any(cancels);
        let missed = self.devices_without_answer();
        let given_up = GivenUp { why, states: std::mem::take(&mut self.cur.pipc.states_so_far), missed };
        self.cur.pipc.forget_state_request();
        if cancelled {
            self.ui_ephemeral.status_message.clear();
        }
        // 終了の再評価より **前** に (確かめられなかった比較が未保存に倒れ、確認が出るように)。保存の続きがタブを切り替え・
        // 閉じるので、1 件ずつ、このタブで行う。残りが行列にある間は、続きの方が待つ。
        let key = self.cur.key;
        while let Some(req) = self.with_project(key, |app| app.cur.pipc.pending_state_queue.pop_front()).flatten() {
            self.with_project(key, |app| app.settle_aborted_plugin_state_request(req, &given_up));
        }
        if cancelled {
            // 保存の知らせに消されないように、その後ろへ。
            self.append_status("プラグインが応答しないため操作を中止しました");
        }
        self.with_project(key, Self::resume_guards_after_giving_up);
        true
    }

    /// 往復を諦めた後: 往復を待っていた「閉じる / 終了」を、今の未保存の状態でやり直す。
    fn resume_guards_after_giving_up(&mut self) {
        // 「保存して続行」の続きは、上の保存 (`finish_save`) が済ませるか捨てた。残っているのは、待つ保存がもう無いもの。
        let waits_for_dialog = self.guard_waits_for_save_as();
        let key = self.cur.key;
        let after_save = self.ui_ephemeral.guard_after_save.take_if(|g| g.project == key && !waits_for_dialog).map(|g| g.action);
        // 録音の終わりを待っているだけの「閉じる / 終了」は、そのまま続ける (`resume_guards_after_takes`)。
        let waits_for_takes = self.cur.recording.is_unsettled();
        let pending = self.cur.pipc.guard_pending_action.take_if(|_| !waits_for_takes);
        let (quit, close): (Vec<_>, Vec<_>) =
            [after_save, pending].into_iter().flatten().partition(|a| matches!(a, DirtyGuardAction::Quit(_)));
        match quit.into_iter().chain(close).next() {
            Some(DirtyGuardAction::Quit(req)) => self.continue_quit(req),
            Some(DirtyGuardAction::CloseTabs(keys)) => self.continue_close_tabs(keys),
            Some(DirtyGuardAction::Revert) => self.request_guarded_action(DirtyGuardAction::Revert),
            None => {}
        }
    }

    /// 答えない host の見張り。`on_tick` から毎回呼ぶ (Tick は daw_audio から来るので、plugin host が固まっても届く)。
    /// `now` は試験が進められるように受け取る。
    pub fn poll_state_roundtrip_watchdog(&mut self, now: Instant) {
        if self.cur.pipc.state_request_sent_at.is_some() {
            self.give_up_on_states(now);
        }
    }

    /// 頼まずに置いてあった往復を、返事を受け取れるようになったタブから始める (どの event の後にも、全タブぶん)。
    pub(crate) fn resume_held_state_requests(&mut self) {
        if !self.cur.pipc.holds_state_request() && !self.tabs.parked.iter().any(|ps: &ProjectState| ps.pipc.holds_state_request()) {
            return;
        }
        self.for_each_tab(|app| {
            if app.cur.pipc.holds_state_request() {
                app.dispatch_front_state_request();
            }
        });
    }

    /// `PluginEvent::PluginStatesSoFar`。
    pub(crate) fn on_states_so_far(&mut self, request: u64, states: Vec<SlotState>) {
        if self.cur.pipc.awaited_state_request == Some(request) {
            self.cur.pipc.states_so_far.extend_from_slice(&states);
            let missed = self.devices_without_answer();
            self.take_in_states(&states, &missed);
            self.cur.pipc.plugin_state_baseline.note_answered_so_far(&missed);
        }
    }

    /// 曲の plugin のうち、途中まで届いた設定 (`states_so_far`) では、今の設定が分からない物。
    pub(crate) fn devices_without_answer(&self) -> HashSet<u64> {
        let states = &self.cur.pipc.states_so_far;
        let unread = missed_devices(states);
        let answered = |id: u64| states.iter().any(|s| s.device_id == id) && !unread.contains(&id);
        self.cur.song_doc.song().all_plugins().map(|p| p.id).filter(|&id| !answered(id)).collect()
    }

    /// 答えの来なかった物は最後に受け取った設定 (無ければ、開いたときの設定) で、`path` に書く。live の Song は応答のたびに書き戻すので、前に保存した
    /// ファイルの設定より古くはならない。確かめられない plugin は、host が居ないときも、変わったものとして数える。
    pub(crate) fn save_with_last_settings(&mut self, path: PathBuf, given_up: &GivenUp) {
        let through = self.cur.pipc.state_request_plugin_edits;
        let reported = self.plugins_left_unsaved(through, &given_up.missed);
        self.count_as_changed(&given_up.missed);
        let counted = self.plugins_left_unsaved(through, &given_up.missed).into_iter().filter(|id| !reported.contains(id)).collect::<Vec<_>>();
        let named = reported.iter().chain(&counted).filter_map(|&id| self.cur.song_doc.plugin_by_id(id));
        let old = OldSettings::new(&path, named.map(|p| self.resolve_name(p)).collect(), given_up.why);
        let saved = SavedPluginState {
            missed: given_up.missed.clone(),
            unanswered: given_up.missed.clone(),
            through_edits: through,
            digest: PluginStateDigest::of(&given_up.states),
            old: Some(old),
            notes: Vec::new(),
        };
        let snapshot = Box::new(self.song_to_save());
        self.finish_save(snapshot, path, self.cur.song_doc.edit_epoch(), Some(saved));
    }

    /// 今の設定が揃っていないまま保存するなら、その記録。`process()` から戻らない物は待っても答えないので、ほかの物が答えて
    /// いても、[`NoAnswer::TimedOut`] と同じに扱う (「保存して終了」を取りやめない)。答えた物は、揃っていなくても数えない: 待って
    /// 保存し直せば取れる。
    pub(crate) fn old_settings(&self, path: &Path, states: &[SlotState]) -> Option<OldSettings> {
        let lost = self.lost_settings(path);
        let unanswered = unanswered_devices(states);
        if unanswered.is_empty() {
            return lost;
        }
        let unanswered = self.cur.song_doc.song().all_plugins().filter(|p| unanswered.contains(&p.id));
        let mut plugins: Vec<String> = unanswered.map(|p| self.resolve_name(p)).collect();
        plugins.extend(lost.into_iter().flat_map(|old| old.plugins).filter(|name| !plugins.contains(name)).collect::<Vec<_>>());
        Some(OldSettings::new(path, plugins, NoAnswer::TimedOut))
    }

    /// `through` までの変更を `missed` のほかは書いて、まだ残る変更のある plugin。
    fn plugins_left_unsaved(&self, through: u64, missed: &HashSet<u64>) -> Vec<u64> {
        let doc = &self.cur.song_doc;
        doc.song().all_plugins().map(|p| p.id).filter(|&id| doc.plugin_edits.outlives_save(id, through, missed)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ステータスバーは 1 行なので、端で切れても、どのプラグインかは読める。
    #[test]
    fn 次の起動の知らせは_名前が先で_多ければ件数にする() {
        let plugins = ["A", "B", "C", "D", "E"].map(String::from).to_vec();
        let old = OldSettings { song: "曲".into(), plugins, why: NoAnswer::TimedOut };
        assert!(old.on_next_launch().starts_with("A、B、C ほか 2 件 (「曲」)"), "{}", old.on_next_launch());
    }
}
