//! handler::plugin_dirty — r.md #160: plugin の中だけが変わったプロジェクトを「未保存」として扱う。
//!
//! plugin の state は Song の外 (plugin の中) にあり、保存のときに `RequestAllStates` の往復で取り直す。
//! だから plugin の窓の中だけを触った変更は Song の dirty (`state_id`) に現れず、そのまま閉じると確認なしで
//! 失われていた。ここが 2 段で拾う:
//!
//! - **A. 報告された変更** — plugin host がユーザーの変更と判定した報告 (`PluginEvent::PluginStateChanged`。
//!   判定の正本は `daw_plugin_host::user_edit`) を device ごとに控える ([`PluginEdits`])。`*`・保存確認・
//!   OS のセッション終了のブロック・autosave は全部 [`SongDoc::is_dirty`] を読むので、それだけで揃う
//!   (OS のセッション終了は応答を待てないので、見るのはこの A の印だけ。下の B は効かない)。
//!   保存が降ろすのは **`RequestAllStates` を送った時点まで** (`ProjectIpc::state_request_plugin_edits`) —
//!   往復の間に来た報告は応答の state に入っている保証が無いので降ろさない。
//! - **B. 報告しない変更** — 閉じる / 終了の前に state を取り直し、基準 ([`PluginStateBaseline`]) と比べる。
//!   違えば A と同じ印を立てて、いつもの保存確認に合流する。基準は「保存した blob」ではなく
//!   **plugin が返した state** の hash (state を渡して取り直すと bytes が変わる plugin で、開くたびに
//!   聞かれないように)。比べるのは、**基準の後でユーザーの手が届いた device だけ** (エディタ窓への入力 =
//!   `SlotState::editor_touch` の変化 / daw_gui が書いた値 = [`AppData::note_plugin_value_written`])。触って
//!   いなくても取るたびに bytes が変わる plugin が多く (実測: 13 個中 9 個。末尾に未初期化の領域を書く /
//!   zip の時刻を含める)、bytes だけで比べると「何も変えていないのに毎回聞かれる」。そういう plugin は、窓を
//!   触った後だけ聞かれる (失うより聞く)。**拾えないもの**: plugin host の入力の hook に見えない操作
//!   (ファイルマネージャからのドロップ、UI が別プロセスにある plugin) と、保存の後で効果が出る操作
//!   (保存をまたぐ非同期のプリセット読み込み) で、かつ plugin が報告もしないもの。
//!
//! autosave は live の Song を書くので、報告された変更が Song の blob にまだ入っていなければ、先に取り直す
//! ([`AppData::autosave_needs_plugin_state`])。

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use common::model::{AutomationTarget, Song};
use common::protocol::{SlotState, WindowEdits};

use crate::app_types::{DirtyGuardAction, PendingStateRequest};
use crate::handler::last_settings::{GivenUp, NoAnswer, OldSettings};
use crate::handler::hold_over::QuitHold;
#[cfg(doc)]
use crate::state::plugin_edits::PluginEdits;
use crate::state::AppData;

/// 閉じる前の比較 (module doc の B) の応答を待つ間、status に出す文言。
pub(crate) const CHECKING_PLUGIN_STATE: &str = "プラグインに未保存の変更が無いか確認しています…";

/// plugin が返した state の指紋 (`device_id` → hash)。blob そのものは持たない (正本は plugin と Song)。
/// hash はこのプロセスの中でしか比べない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginStateDigest(HashMap<u64, u64>);

impl PluginStateDigest {
    /// 取得に失敗した device (`SlotState::error`) は入れない (比べる相手が無い)。
    pub(crate) fn of(states: &[SlotState]) -> Self {
        let hash = |s: &SlotState| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            // `controller_state` は入れない: 開いていたタブなど見方の設定なので、それだけで「保存しますか」を出さない。
            s.data.hash(&mut h);
            s.ara_archive.hash(&mut h);
            h.finish()
        };
        Self(states.iter().filter(|s| s.error.is_none()).map(|s| (s.device_id, hash(s))).collect())
    }

    /// `other` にしか無い device を足す (既にある device の指紋は変えない)。
    fn add_missing(&mut self, other: Self) {
        for (id, hash) in other.0 {
            self.0.entry(id).or_insert(hash);
        }
    }
}

/// 保存が plugin から取り直してファイルに書いた state。
pub(crate) struct SavedPluginState {
    /// 今の設定を取れなかった device ([`missed_devices`])。その窓での変更は、未保存のまま残す。
    pub missed: HashSet<u64>,
    /// `missed` のうち、待っても答えない device。
    pub unanswered: HashSet<u64>,
    /// その `RequestAllStates` を送った時点の [`PluginEdits::last`] (`missed` のほかは、ここまでがファイルに入った)。
    pub through_edits: u64,
    pub digest: PluginStateDigest,
    /// 答えを受け取れず、最後に受け取った設定で書いた。host が落ちる前の変更を失った物も含む。
    pub old: Option<OldSettings>,
    /// 設定を入れられなかった plugin の知らせ。
    pub notes: Vec<String>,
}

/// host が値を書き続ける plugin (param にオートメーションのクリップか変調が掛かっている)。state が再生位置で
/// 動くので、閉じるときの比較から外す — 比べると「再生しただけで保存を聞かれる」。ユーザーが窓で触った分は
/// 報告 (module doc の A) が拾う。
fn host_driven_devices(song: &Song) -> HashSet<u64> {
    let device = |target: &AutomationTarget| match target {
        AutomationTarget::PluginParam { device_id, .. } => Some(*device_id),
        _ => None,
    };
    let stores = std::iter::once((song.song_lanes.as_slice(), song.song_mod_routings.as_slice()))
        .chain(song.tracks.iter().map(|t| (t.automation_lanes.as_slice(), t.mod_routings.as_slice())));
    let mut driven = HashSet::new();
    for (lanes, routings) in stores {
        let automated = lanes.iter().filter(|l| !l.clips.is_empty() || !l.session_clips.is_empty());
        driven.extend(automated.filter_map(|l| device(&l.target)));
        driven.extend(routings.iter().filter_map(|r| device(&r.target)));
    }
    driven
}

/// 閉じるときの比較 (module doc の B) の基準。
#[derive(Debug, Default)]
pub struct PluginStateBaseline {
    /// 基準を持っている device の指紋 (読み込み直後か、最後の保存で plugin が返した state)。
    known: PluginStateDigest,
    /// 基準の無い plugin が載った。読み込みが全部確定したら取り寄せる
    /// ([`AppData::request_plugin_state_baseline_if_due`])。
    due: bool,
    /// 基準を取った後でユーザーの手が届いた device (module doc の B)。比べるのはこの device だけ。保存で
    /// 基準を取り直すと降りる。instance を作り直しても残す (削除 → undo で、触った後の state から載せ直した
    /// device を見逃さない)。
    reached: HashSet<u64>,
    /// device ごとの、最後に受け取った `SlotState::editor_touch`。違う値が来たら、その間に窓を触った。
    seen_touch: HashMap<u64, u64>,
    /// いま出ている state の要求を送った後で、daw_gui が値を書いた device。その値が応答の state に入っている
    /// 保証は無いので、保存の応答では `reached` から降ろさない。
    written_since_request: HashSet<u64>,
    /// host に載せたことのある device。`known` に無ければ、まだ一度も答えを受け取れていない。
    loaded: HashSet<u64>,
    /// 最後に答えを受け取った後で、窓が開いていた device。
    windows: HashSet<u64>,
    /// host が落ちたときに、受け取っていない変更があった (かもしれない) device。保存がそれを知らせて降ろす。
    lost: HashSet<u64>,
    /// 読み込みで設定を戻せず、その後ユーザーの手が届いていない device。plugin の中は既定の値なので、曲の設定に書き戻さない。
    unrestored: HashSet<u64>,
}

impl PluginStateBaseline {
    /// host の応答 (種類を問わない) の `editor_touch` を見る。前に受け取った値と違う device は、その間に
    /// エディタ窓へ入力が届いた。`0` は「この instance の窓にはまだ届いていない」で、載せ直すとここへ戻る。
    pub(crate) fn observe_touches(&mut self, states: &[SlotState]) {
        for s in states.iter().filter(|s| s.editor_touch != 0) {
            if self.seen_touch.insert(s.device_id, s.editor_touch) != Some(s.editor_touch) {
                self.reached.insert(s.device_id);
                self.unrestored.remove(&s.device_id);
            }
        }
    }

    /// `device_id` の窓を開く。
    pub(crate) fn note_window_opened(&mut self, device_id: u64) {
        self.windows.insert(device_id);
    }

    /// 答えを受け取った。`open` = いま開いている窓 (この先の変更は、まだ受け取っていない)。
    pub(crate) fn note_answered(&mut self, open: impl Iterator<Item = u64>) {
        self.windows = open.collect();
    }

    /// 答えの途中までを受け取った。`missed` = まだ今の設定が分からない device。残りを答えている間、窓は動かない。
    pub(crate) fn note_answered_so_far(&mut self, missed: &HashSet<u64>) {
        self.windows.retain(|id| missed.contains(id));
    }

    /// host がまた動く。`open` = いま開いている窓 (答えを受け取らないまま、この先に変わる)。
    pub(crate) fn note_running_again(&mut self, open: impl Iterator<Item = u64>) {
        self.windows.extend(open);
    }

    /// daw_gui が plugin の値を書いた。
    fn note_written(&mut self, device_id: u64) {
        self.reached.insert(device_id);
        self.written_since_request.insert(device_id);
        self.unrestored.remove(&device_id);
    }

    /// plugin を host に載せた。`restored` = 曲の設定を戻せた。
    pub(crate) fn note_loaded(&mut self, device_id: u64, restored: bool) {
        self.loaded.insert(device_id);
        if restored {
            self.unrestored.remove(&device_id);
        } else {
            self.unrestored.insert(device_id);
        }
    }

    pub(crate) fn unrestored(&self) -> &HashSet<u64> {
        &self.unrestored
    }

    /// state の要求を送った。ここまでに書いた値は、応答の state に入る。
    pub(crate) fn note_request_sent(&mut self) {
        self.written_since_request.clear();
    }

    /// 保存が `saved` の state をファイルに書いた。以後はそれが基準 (state を取れなかった device の基準は
    /// 前のまま残す) で、その state に入っている分の「手が届いた」を降ろす。
    fn rebase(&mut self, saved: PluginStateDigest) {
        let pending = &self.written_since_request;
        self.reached.retain(|id| !saved.0.contains_key(id) || pending.contains(id));
        self.known.0.extend(saved.0);
    }

    /// 変わったとみなす device: **基準の後でユーザーの手が届いていて** (`reached`)、基準と state の bytes が違うか、
    /// state を取れなかった (変わったか分からない — 基準が無くても、`skip` でも同じ) もの。
    /// bytes だけでは比べない — 触っていなくても取るたびに bytes が変わる plugin が多い (module doc の B)。
    /// `skip` の device は比べない。片方にしか無い device は数えない — device の増減は Song の編集で、
    /// そちらの dirty が見ている。
    fn changed_since_baseline(&self, states: &[SlotState], skip: &HashSet<u64>) -> Vec<u64> {
        let now = PluginStateDigest::of(states);
        let unread = missed_devices(states);
        let differs = |id: &u64| !skip.contains(id) && self.known.0.get(id).is_some_and(|saved| now.0.get(id) != Some(saved));
        let changed = |id: &u64| self.reached.contains(id) && (unread.contains(id) || differs(id));
        let mut ids: Vec<u64> = states.iter().map(|s| s.device_id).filter(changed).collect();
        ids.sort_unstable();
        ids
    }
}

/// 応答に今の設定が入っていない device: 取り出しに失敗したか、受け取らせられなかった編集が残っている。
pub(crate) fn missed_devices(states: &[SlotState]) -> HashSet<u64> {
    let missed = states.iter().filter(|s| s.error.is_some() || s.window_edits == WindowEdits::Left);
    missed.map(|s| s.device_id).collect()
}

/// 応答のうち、`process()` から戻らず答えられなかった device。
pub(crate) fn unanswered_devices(states: &[SlotState]) -> HashSet<u64> {
    states.iter().filter(|s| s.unanswered).map(|s| s.device_id).collect()
}

impl AppData {
    // ---- A. 報告された変更 ----------------------------------------------------

    /// `PluginEvent::PluginStateChanged`: ユーザーが plugin の窓の中で中身を変えた。削除済みの device 宛て
    /// (遅れて届いた報告) は捨てる。
    pub(crate) fn on_plugin_state_changed(&mut self, device_id: u64) {
        if self.cur.song_doc.plugin_by_id(device_id).is_some() {
            self.cur.song_doc.plugin_edits.note(device_id);
        }
    }

    /// `PluginEvent::PluginStateNotCarried`: 作り直しで、直前の設定が一部失われた。続けて起きたら、並べて知らせる。
    pub(crate) fn on_plugin_state_not_carried(&mut self, device_id: u64, reason: &str) {
        const LOST: &str = "作り直したときに、直前の設定を全部は引き継げませんでした";
        let Some(plugin) = self.cur.song_doc.plugin_by_id(device_id) else { return };
        let note = format!("プラグイン {}: {LOST} ({reason})", self.resolve_name(plugin));
        if !self.ui_ephemeral.status_message.contains(LOST) {
            self.ui_ephemeral.status_message.clear();
        }
        self.append_status(&note);
    }

    /// 応答を集める直前に host が受け取らせた窓での編集を、報告された変更として数える。
    pub(crate) fn note_window_edits(&mut self, states: &[SlotState]) {
        let through = self.cur.pipc.state_request_plugin_edits;
        let edits = &mut self.cur.song_doc.plugin_edits;
        for s in states {
            match s.window_edits {
                // `Left` = 入っていない編集が残っている ([`missed_devices`] なので、保存しても未保存のまま)。
                WindowEdits::Taken | WindowEdits::Left => edits.note_included(s.device_id, through),
                WindowEdits::Reported => {}
            }
        }
    }

    // ---- B. 基準 --------------------------------------------------------------

    /// plugin を host に載せた (`SlotPluginLoaded`)。その device の基準はまだ無い (載せ直しなら前の基準が残る)。
    pub(crate) fn mark_plugin_state_baseline_due(&mut self) {
        self.cur.pipc.plugin_state_baseline.due = true;
    }

    /// 基準を取る段になっていれば取り寄せる。読み込みが全部確定してから (`handle_event` の一番外側の終わりで
    /// `resume_after_plugin_loads` と並べて呼ぶ)。書き出し / 解析の間は応答が捨てられるので、終わるまで待つ。
    /// 取り寄せ中に別の plugin が載ったら、その応答に新しい plugin が入っている保証は無いので、済んでから
    /// もう一度取る (`due` は応答では降ろさず、ここで要求を積むときに降ろす)。
    pub(crate) fn request_plugin_state_baseline_if_due(&mut self) {
        if !self.cur.pipc.plugin_state_baseline.due
            || self.shutdown.is_shutting_down()
            || self.plugin_loads_pending()
            || self.export_or_analysis_busy()
            || self.ipc.plugin_tx.is_none()
            || self.cur.pipc.pending_state_queue.iter().any(|r| matches!(r, PendingStateRequest::Baseline))
            // 答えないと分かっている間は、頼み続けない。
            || self.ipc.stuck_plugin.is_some()
            // 答えない plugin が、「保存せず閉じる」の答えを待たせないように。
            || !self.save_guard_idle()
        {
            return;
        }
        self.cur.pipc.plugin_state_baseline.due = false;
        // 読み込んだ plugin を全部消した後なら、取るものが無い。
        if self.song_has_plugin() {
            self.enqueue_state_request(PendingStateRequest::Baseline);
        }
    }

    /// `PendingStateRequest::Baseline` の応答。基準の無い device の分だけ足す — 既に基準のある device を
    /// 上書きすると、その間の報告の無い変更が基準に溶けて見えなくなる。
    pub(crate) fn finish_plugin_state_baseline(&mut self, states: &[SlotState]) {
        let baseline = &mut self.cur.pipc.plugin_state_baseline;
        baseline.known.add_missing(PluginStateDigest::of(states));
        if !baseline.due {
            // 設定を持たない (答えに居ない) 物には、確かめることが無い。
            baseline.loaded.retain(|id| states.iter().any(|s| s.device_id == *id));
        }
    }

    /// 保存が plugin から取った state をファイルに書いた。以後はそれが基準。
    pub(crate) fn rebase_plugin_state_on_save(&mut self, saved: PluginStateDigest) {
        self.cur.pipc.plugin_state_baseline.rebase(saved);
        // 終了の途中の保存 (「保存して終了」) の後で、同じ state をもう一度比べない。
        self.cur.pipc.unreported_check_passed = true;
    }

    /// 変更が live の Song にまだ入っていない plugin の名前。
    pub(crate) fn stale_plugin_names(&self) -> Option<String> {
        let doc = &self.cur.song_doc;
        self.joined_names(doc.song().all_plugins().filter(|p| doc.plugin_edits.is_stale(p.id)))
    }

    fn joined_names<'a>(&self, plugins: impl Iterator<Item = &'a common::model::PluginInstance>) -> Option<String> {
        let names: Vec<String> = plugins.map(|p| self.resolve_name(p)).collect();
        (!names.is_empty()).then(|| names.join("、"))
    }

    /// 窓での変更をまだ受け取っておらず、保存に入らない plugin の名前 (設定を返せなかった物は、失敗として別に知らせる)。
    pub(crate) fn late_plugin_names(&self, states: &[SlotState]) -> Option<String> {
        let late = |id: u64| states.iter().any(|s| s.device_id == id && s.error.is_none() && s.window_edits == WindowEdits::Left);
        self.joined_names(self.cur.song_doc.song().all_plugins().filter(|p| late(p.id)))
    }

    /// daw_gui が plugin の値を書いた (インスペクタのツマミ / レーンの既定値)。Song の編集なので未保存の印は
    /// そちらで立つが、undo で Song だけが戻ると plugin の値は動いたまま残り得るので、閉じるときに比べる。
    pub(crate) fn note_plugin_value_written(&mut self, device_id: u64) {
        self.cur.pipc.plugin_state_baseline.note_written(device_id);
    }

    // ---- B. 閉じるときの比較 --------------------------------------------------

    /// 閉じる / 終了の前に、報告の無い変更を比べる必要があるか。未保存なら確認モーダルがどのみち出るので
    /// 比べない。比べる相手 (基準のある plugin) が無い / host が居ないなら比べない。
    #[must_use]
    pub(crate) fn needs_unreported_check(&self) -> bool {
        if self.cur.pipc.unreported_check_passed
            || self.cur.song_doc.is_dirty()
            || self.ipc.plugin_tx.is_none()
        {
            return false;
        }
        let baseline = &self.cur.pipc.plugin_state_baseline.known;
        self.cur.song_doc.song().all_plugins().any(|p| baseline.0.contains_key(&p.id))
    }

    /// state を取り直す。`action` は応答 ([`Self::finish_unreported_check`]) の後で
    /// `request_guarded_action` がやり直す (待ち行列が空になったときの既存の再評価に乗る)。
    pub(crate) fn begin_unreported_check(&mut self, action: DirtyGuardAction) {
        self.cur.pipc.guard_pending_action = Some(action);
        // 応答はふつう数 ms で来る。host が詰まっていると最長で watchdog の 30 秒待つので、閉じる操作が
        // 効いていないように見えないよう理由を出しておく。
        self.ui_ephemeral.status_message = self.waiting_note(CHECKING_PLUGIN_STATE);
        self.enqueue_state_request(PendingStateRequest::UnreportedCheck);
        self.refresh_answer_wait(std::time::Instant::now());
    }

    /// 待っている間だけの知らせ `note` を status から外す。ほかの知らせの後ろに並べてあれば、そちらは残す。
    pub(crate) fn withdraw_status(&mut self, note: &str) {
        let status = &mut self.ui_ephemeral.status_message;
        if let Some(rest) = status.strip_suffix(note) {
            status.truncate(rest.trim_end_matches(" — ").len());
        }
    }

    /// `PendingStateRequest::UnreportedCheck` の応答。基準と違えば未保存にする (続く再評価が確認モーダルを出す)。
    /// 同じなら、この閉じる / 終了の間はもう比べない。
    pub(crate) fn finish_unreported_check(&mut self, states: &[SlotState]) {
        self.end_waiting_note(CHECKING_PLUGIN_STATE);
        if !self.note_unreported_changes(states) {
            self.cur.pipc.unreported_check_passed = true;
        }
    }

    /// `states` のうち、基準と違う (違うかもしれない) device を、変わったものとして数える。あれば `true`。
    pub(crate) fn note_unreported_changes(&mut self, states: &[SlotState]) -> bool {
        let skip = host_driven_devices(self.cur.song_doc.song());
        let changed = self.cur.pipc.plugin_state_baseline.changed_since_baseline(states, &skip);
        if !changed.is_empty() {
            tracing::info!(device_ids = ?changed, "plugin state differs from the saved baseline; treating the project as unsaved");
        }
        let through = self.cur.pipc.state_request_plugin_edits;
        changed.iter().for_each(|&id| self.cur.song_doc.plugin_edits.note_included(id, through));
        !changed.is_empty()
    }

    /// 閉じる / 終了の一連の確認を新しく始める: 前回の「比べて同じだった」を全タブで忘れる。
    pub(crate) fn reset_unreported_checks(&mut self) {
        self.for_each_tab(|app| app.cur.pipc.unreported_check_passed = false);
    }

    /// state の往復を破棄した (host が応答しない / 居なくなった) ときの、ここが積んだ要求の後始末。
    ///
    /// - 比較 (`UnreportedCheck`): 確かめられなかったので **変わったものとして扱う** (未保存にする)。終了は
    ///   確認モーダルに戻り、「保存せず終了」で抜けられる。黙って閉じて失うより聞く。
    /// - 基準 (`Baseline`): もう一度取る段に戻す。取り直さないと、その plugin は次の保存まで比べられない。固まっていると
    ///   分かっている間は積まない。
    /// - 復元: 置き換わる作業を残せないので復元しない (候補は残る)。
    /// - 保存: 最後に受け取った設定で書く ([`AppData::save_with_last_settings`])。
    /// - autosave: 取り直せなかった state のまま書く (何も残さないより、Song の編集だけでも残す)。
    pub(crate) fn settle_aborted_plugin_state_request(&mut self, dropped: PendingStateRequest, given_up: &GivenUp) {
        match dropped {
            PendingStateRequest::UnreportedCheck => {
                self.end_waiting_note(CHECKING_PLUGIN_STATE);
                self.note_unreported_changes(given_up.states());
                self.count_as_changed(&given_up.missed);
            }
            PendingStateRequest::Baseline => self.cur.pipc.plugin_state_baseline.due = true,
            PendingStateRequest::Autosave => self.autosave_without_settings(given_up),
            PendingStateRequest::RestoreRecovery(path) => self.report_recovery_failure(
                path,
                "復元",
                &anyhow::anyhow!("プラグインが応答しないため、今の作業を控えに残せません"),
            ),
            PendingStateRequest::Save { path, .. } => self.save_with_last_settings(path, given_up),
            _ => {}
        }
    }

    /// 全 plugin を、確かめられなかったものとして数える ([`Self::count_as_changed`])。
    pub(crate) fn count_all_as_changed(&mut self) {
        let all = self.cur.song_doc.song().all_plugins().map(|p| p.id).collect();
        self.count_as_changed(&all);
    }

    /// 確かめられなかった plugin `missed` のうち、host に載ったことのある物を、変わったものとして数える。
    pub(crate) fn count_as_changed(&mut self, missed: &HashSet<u64>) {
        let baseline = &self.cur.pipc.plugin_state_baseline;
        let unsure = |id: &u64| baseline.known.0.contains_key(id) || baseline.loaded.contains(id);
        let ids: Vec<u64> = self.cur.song_doc.song().all_plugins().map(|p| p.id).filter(|id| missed.contains(id) && unsure(id)).collect();
        ids.into_iter().for_each(|id| self.cur.song_doc.plugin_edits.note(id));
    }

    /// plugin host が落ちた。受け取っていなかった変更は、もう戻らない: 起こし直した後も未保存のまま残し、次の保存で知らせる。
    /// 戻り値 = いま出す知らせ。
    pub(crate) fn note_changes_lost_with_host(&mut self) -> Option<String> {
        let doc = &self.cur.song_doc;
        let windows = &self.cur.pipc.plugin_state_baseline.windows;
        let lost = |id: &u64| doc.plugin_edits.is_stale(*id) || windows.contains(id);
        let ids: Vec<u64> = doc.song().all_plugins().map(|p| p.id).filter(lost).collect();
        let discarded = Self::discarded_on_quit(&self.cur);
        // 古い設定で保存したときに知らせた物だけなら、聞き直さない。
        let known = ids.iter().all(|&id| doc.plugin_edits.is_stale(id));
        let saved = Self::saved_with_old_settings(&self.cur).filter(|_| known).cloned();
        for &id in &ids {
            self.cur.song_doc.plugin_edits.note(id);
        }
        if discarded {
            // 捨てると答えた曲のことなので、聞き直さない。
            self.cur.pipc.quit_hold = QuitHold::Discarded { content: self.cur.song_doc.content_mark() };
        } else if let Some(old) = saved {
            self.cur.pipc.quit_hold = QuitHold::SavedWithOldSettings { old, content: self.cur.song_doc.content_mark() };
        }
        let baseline = &mut self.cur.pipc.plugin_state_baseline;
        baseline.windows.clear();
        baseline.lost.extend(ids);
        self.lost_plugin_names().map(|names| format!("{names}: 落ちる直前の変更は、失われたかもしれません"))
    }

    fn lost_plugin_names(&self) -> Option<String> {
        let lost = &self.cur.pipc.plugin_state_baseline.lost;
        self.joined_names(self.cur.song_doc.song().all_plugins().filter(|p| lost.contains(&p.id)))
    }

    /// 保存に、host が落ちる前の変更が入っていないなら、その記録。
    pub(crate) fn lost_settings(&self, path: &std::path::Path) -> Option<OldSettings> {
        let lost = &self.cur.pipc.plugin_state_baseline.lost;
        let plugins = self.cur.song_doc.song().all_plugins().filter(|p| lost.contains(&p.id));
        let plugins: Vec<String> = plugins.map(|p| self.resolve_name(p)).collect();
        (!plugins.is_empty()).then(|| OldSettings::new(path, plugins, NoAnswer::Lost))
    }

    /// 失った変更のことを、保存が知らせた。
    pub(crate) fn forget_lost_settings(&mut self) {
        self.cur.pipc.plugin_state_baseline.lost.clear();
    }

    // ---- autosave -------------------------------------------------------------

    /// autosave の前に plugin の state を取り直す必要があるか: 報告された変更が live の Song の blob に
    /// まだ入っていない (取り直しても取れなかった変更は除く)。host が居なければ取り直せないので、今ある blob のまま書く。
    ///
    /// 保存確認の最中 (モーダル表示中 / 「保存」の完了待ち / 閉じる前の待ち) も取り直さない — 待ち行列に
    /// 往復が居ると「保存しない」で閉じる操作が待たされ、その応答が捨てたはずの autosave を書き直す。
    #[must_use]
    pub(crate) fn autosave_needs_plugin_state(&self) -> bool {
        self.cur.song_doc.plugin_edits.any_wants_autosave()
            && self.ipc.plugin_tx.is_some()
            && self.ipc.stuck_plugin.is_none()
            && !self.export_or_analysis_busy()
            && self.song_has_plugin()
            && self.save_guard_idle()
    }

    /// `PendingStateRequest::Autosave` の応答 (か破棄)。待っている間に保存された / 捨てられたなら書かない
    /// (clean な文書に、ファイルより新しい autosave を残すと次の起動で復元を聞かれる)。
    pub(crate) fn finish_plugin_state_for_autosave(&mut self) {
        if self.cur.song_doc.is_dirty() {
            self.write_autosave();
        }
    }

    /// autosave のために頼んだ設定を受け取れなかった。
    fn autosave_without_settings(&mut self, given_up: &GivenUp) {
        // 持ち越して終わるために頼んだ物は、比較と同じに扱う (黙って終わらずに聞く)。
        if matches!(self.cur.pipc.guard_pending_action, Some(DirtyGuardAction::Quit(_))) {
            self.count_as_changed(&given_up.missed);
            if self.can_hold_over() {
                self.refuse_hold_over_without_settings();
            }
        }
        self.finish_plugin_state_for_autosave();
    }

    /// 取り直しを積む (既に積んであれば何もしない)。応答で [`Self::write_autosave`] が書く。
    pub(crate) fn request_plugin_state_for_autosave(&mut self) {
        let queued = self.cur.pipc.pending_state_queue.iter().any(|r| matches!(r, PendingStateRequest::Autosave));
        if !queued {
            self.enqueue_state_request(PendingStateRequest::Autosave);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// エディタ窓へ入力が届いていない instance の state。
    fn state(device_id: u64, data: &[u8]) -> SlotState {
        touched(device_id, data, 0)
    }

    /// 入力の印が `editor_touch` の state。
    fn touched(device_id: u64, data: &[u8], editor_touch: u64) -> SlotState {
        SlotState { sound: 0, device_id, data: Some(data.to_vec()), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch, window_edits: Default::default() }
    }

    /// `states` を保存した直後 (それが基準で、手が届いた device は無い)。
    fn saved(states: &[SlotState]) -> PluginStateBaseline {
        let mut baseline = PluginStateBaseline::default();
        baseline.observe_touches(states);
        baseline.rebase(PluginStateDigest::of(states));
        baseline
    }

    /// 閉じる前の応答が `now` のとき、変更とみなす device。
    fn changed(baseline: &mut PluginStateBaseline, now: &[SlotState], skip: &[u64]) -> Vec<u64> {
        baseline.observe_touches(now);
        baseline.changed_since_baseline(now, &skip.iter().copied().collect())
    }

    /// 比べるのは両方にある device だけ。取得に失敗した device は、触っていれば (基準が無くても、host が値を書き続ける物でも)
    /// 変わったものとして扱う。
    #[test]
    fn digest_compares_only_devices_present_on_both_sides() {
        let mut baseline = saved(&[state(1, b"a"), state(2, b"b")]);
        assert!(changed(&mut baseline, &[touched(1, b"a", 7), touched(2, b"b", 7)], &[]).is_empty());
        let now = [touched(1, b"a", 7), touched(2, b"changed", 7)];
        assert_eq!(changed(&mut baseline, &now, &[]), [2]);
        assert!(changed(&mut baseline, &now, &[2]).is_empty(), "host が値を書き続ける device");
        let page = SlotState { controller_state: Some(vec![3]), ..touched(1, b"a", 7) };
        assert!(changed(&mut baseline, &[page], &[]).is_empty(), "画面側だけの設定");
        assert!(changed(&mut baseline, &[touched(1, b"a", 7), touched(3, b"new", 7)], &[]).is_empty(), "増えた device");
        let failed = |id| SlotState { error: Some("save failed".into()), data: None, ..touched(id, b"", 7) };
        let now = [failed(1), failed(2), failed(3)];
        assert_eq!(changed(&mut baseline, &now, &[2]), [1, 2, 3], "触った device の state を取れなければ、変わったものとして聞く");
        let mut untouched = saved(&[touched(1, b"a", 7)]);
        assert!(changed(&mut untouched, &[failed(1)], &[]).is_empty(), "触っていない device");
    }

    /// bytes が違っても、基準の後でユーザーの手が届いていない device は変更に数えない (触っていなくても
    /// 取るたびに bytes が変わる plugin)。手が届いた = 窓への入力か、daw_gui が書いた値。
    #[test]
    fn bytes_alone_do_not_count_without_evidence_that_the_user_reached_the_plugin() {
        let at_save = [state(1, b"a"), touched(2, b"b", 7)];
        let now = [state(1, b"padding differs"), touched(2, b"timestamp differs", 7)];
        let mut baseline = saved(&at_save);
        assert!(changed(&mut baseline, &now, &[]).is_empty(), "入力の印が保存のときと同じ");
        baseline.note_written(1);
        assert_eq!(changed(&mut baseline, &now, &[]), [1], "daw_gui が値を書いた");

        let mut baseline = saved(&at_save);
        let reached = [touched(1, b"padding differs", 8), touched(2, b"timestamp differs", 9)];
        assert_eq!(changed(&mut baseline, &reached, &[]), [1, 2], "保存の後で窓を触った");
    }

    /// 窓を触った device は、instance を載せ直して印が `0` に戻っても比べる (削除 → undo で、触った後の state から
    /// 載せ直した device)。触っていない device は、載せ直しても比べない。
    #[test]
    fn a_reached_device_stays_reached_across_an_instance_reload() {
        let mut baseline = saved(&[touched(1, b"a", 7), touched(2, b"b", 7)]);
        // 閉じる前の比較ではない応答 (削除の前の取り直し) が、device 1 への入力を運んできた。
        baseline.observe_touches(&[touched(1, b"edited", 9), touched(2, b"b", 7)]);
        let now = [state(1, b"edited"), state(2, b"timestamp differs")];
        assert_eq!(changed(&mut baseline, &now, &[]), [1]);
    }

    /// 保存は、その state に入っている分の「手が届いた」を降ろす。state の要求を送った後で書いた値は降ろさない
    /// (応答の state に入っている保証が無い)。
    #[test]
    fn saving_clears_reach_except_for_values_written_after_the_request_was_sent() {
        let mut baseline = saved(&[state(1, b"a"), state(2, b"b")]);
        baseline.note_written(2);
        baseline.note_request_sent();
        baseline.note_written(1);
        baseline.rebase(PluginStateDigest::of(&[state(1, b"a2"), state(2, b"b2")]));
        assert_eq!(changed(&mut baseline, &[state(1, b"a3"), state(2, b"b3")], &[]), [1]);
    }

    /// 比較から外すのは、host が値を書く device だけ: param にクリップのあるレーンか変調が掛かっている。
    /// クリップの無いレーン (ツマミの既定値を持つだけ) は外さない。
    #[test]
    fn only_devices_the_host_keeps_writing_to_are_skipped() {
        use common::model::{AutomationClip, AutomationLane, ModRouting, Polarity, Track};
        let param = |device_id| AutomationTarget::PluginParam { device_id, param_id: 0, legacy_device_index: None };
        let mut automated = AutomationLane::new(param(1), 0.0);
        automated.clips.push(AutomationClip::default());
        let routing =
            ModRouting { id: 1, target: param(3), source_id: 1, depth: 0.5, polarity: Polarity::default(), enabled: true };
        let track = Track {
            automation_lanes: vec![automated, AutomationLane::new(param(2), 0.0)],
            mod_routings: vec![routing],
            ..Track::default()
        };
        let song = Song {
            tracks: vec![track],
            song_lanes: vec![AutomationLane::new(AutomationTarget::SongTempo, 120.0)],
            ..Song::default()
        };
        assert_eq!(host_driven_devices(&song), HashSet::from([1, 3]));
    }

    /// 後から足した plugin の基準を取るとき、既にある device の基準は動かさない。
    #[test]
    fn a_later_baseline_does_not_overwrite_known_devices() {
        let mut baseline = saved(&[state(1, b"at load")]);
        baseline.known.add_missing(PluginStateDigest::of(&[state(1, b"touched since"), state(2, b"new")]));
        assert_eq!(changed(&mut baseline, &[touched(1, b"touched since", 7), touched(2, b"new", 7)], &[]), [1]);
    }
}
