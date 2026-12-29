//! handler::recovery — autosave (sidecar / recovery_dir) と、クラッシュ復旧 modal の
//! 復元 / 破棄、 正常終了 / タブを閉じるときの recovery file と未保存の置き場の掃除。
//!
//! `handler/project.rs` から機械分割した `impl AppData` メソッド群 (挙動は元と同一、
//! サイズ budget = 不変条件 9)。
use crate::app::PendingStateRequest;
use crate::handler::tabs::is_same_file;
use crate::state::*;
use anyhow::Context as _;
use std::path::{Path, PathBuf};

impl AppData {
    /// 未保存のまま 60 秒経っていれば autosave する (`pub` は integration test が間隔を進めて呼ぶため)。
    pub fn maybe_autosave(&mut self) {
        if !self.cur.song_doc.is_dirty() {
            return;
        }
        if self.cur.song_doc.last_autosave.elapsed() < std::time::Duration::from_secs(60) {
            return;
        }
        // r.md #160: plugin の窓の中の変更は Song の blob にまだ入っていない (plugin の中にある)。先に取り直す —
        // そのまま書くと、plugin だけを触った作業が recovery に載らない。応答で `write_autosave` が書く。
        if self.autosave_needs_plugin_state() {
            self.request_plugin_state_for_autosave();
            return;
        }
        self.write_autosave();
    }

    /// 未保存の中身 (live の Song) を autosave の置き場へ書く。間隔と plugin state の取り直しは
    /// [`Self::maybe_autosave`] が見る。
    pub(crate) fn write_autosave(&mut self) {
        // 印を付けられなくても書く (書かないと作業ごと失う。理由はログに出ている)。
        let _ = self.settle_unsaved_place_of_saved_doc();
        // 保存先決定: file_path Some なら sidecar、 None なら recovery_dir。
        let autosave_path = match self.cur.song_doc.file_path.as_ref() {
            Some(orig) => common::recovery::sidecar_for(orig),
            None => {
                let Some(dir) =
                    self.ui_prefs.app_dirs.as_ref().map(|d| d.recovery_dir())
                else {
                    // 永続化先未設定 (= test 等)。 未保存 project の autosave は skip。
                    return;
                };
                if let Err(e) = common::recovery::ensure_recovery_dir(&dir) {
                    tracing::warn!(error = ?e, "failed to create recovery dir");
                    return;
                }
                common::recovery::recovery_path_for(&dir, self.cur.song_doc.unsaved.id())
            }
        };

        // autosave も表示状態を同梱する (= ダーティでなくても view が
        // 永続化される → スクロール/ズーム変更が `*` を立てずに次回 open で復元される)。
        // serialize と書き込みは worker (`autosave_writer`、UI を止めない)。ここは snapshot を渡すだけ
        // (曲の複製は plugin の state を共有するので安い)。
        let content = self.autosave_content();
        if crate::autosave_writer::writer().spawn_write(autosave_path, content) {
            self.cur.song_doc.last_autosave = std::time::Instant::now();
        }
    }

    /// 控えに書く、live の中身。
    pub(crate) fn autosave_content(&mut self) -> crate::autosave_writer::AutosaveContent {
        let view = self.snapshot_view_state();
        let mut song = self.song_to_save();
        crate::app_types::stamp_plugin_names(&self.ipc.plugin_db, &mut song);
        let project_dir = self.project_dir();
        let release = self.cur.recording.takes_written_with(&song, project_dir.as_deref());
        crate::autosave_writer::AutosaveContent { song, view, release }
    }

    /// autosave (sidecar / recovery file) を消す唯一の口。書きかけの autosave が後から書き戻さないよう
    /// [`crate::autosave_writer::AutosaveWriter::remove`] を通す。`what` はログの文言。
    /// 失敗はログだけ。ユーザーに見せるなら [`Self::try_remove_autosave_file`]。
    pub(crate) fn remove_autosave_file(path: &Path, what: &str) {
        if let Err(e) = Self::try_remove_autosave_file(path, what) {
            tracing::warn!(error = ?e, path = %path.display(), "failed to remove {what}");
        }
    }

    fn try_remove_autosave_file(path: &Path, what: &str) -> std::io::Result<()> {
        if crate::autosave_writer::writer().remove(path)? {
            tracing::info!(path = %path.display(), "removed {what}");
        }
        Ok(())
    }

    /// 復元候補を一覧から外す唯一の口。残りが無ければ modal も閉じる。
    fn forget_recovery_candidate(&mut self, path: &Path) {
        self.ui_ephemeral.recovery_failures.remove(path);
        self.ui_ephemeral.recovery_candidates.retain(|c| c != path);
        if self.ui_ephemeral.recovery_candidates.is_empty() {
            self.ui_ephemeral.show_recovery_modal = false;
        }
    }

    /// 候補の復元 / 破棄 (`verb`) に失敗した: 候補は残し、理由を modal の行と status に出す。
    pub(crate) fn report_recovery_failure(&mut self, path: PathBuf, verb: &str, error: &anyhow::Error) {
        tracing::error!(path = %path.display(), error = %format!("{error:#}"), "recovery failed: {verb}");
        self.ui_ephemeral.status_message = format!("{verb}失敗: {}: {error:#}", path.display());
        self.ui_ephemeral.recovery_failures.insert(path, format!("{verb}できません: {error:#}"));
        // 復元の途中でタブを切り替えていると畳まれている。
        self.ui_ephemeral.show_recovery_modal = true;
    }

    /// 手動保存成功後に、 この project に紐づく autosave を削除する。
    /// `maybe_autosave` が書く 2 箇所 (sidecar / session recovery file) を両方
    /// 消し、 `recovery_candidates` からも除く。 これで save 直後に unclean
    /// exit (クラッシュ / 強制終了) しても、 次回起動の recovery modal に
    /// 「save より古い」 候補が出ず、 保存内容を巻き戻すリスクを断つ。
    ///
    /// `previous_path` = 保存前の `file_path`。Save As で path が変わったら、元のファイルの sidecar も消す —
    /// そこに写っていた未保存の作業は新しいファイルに保存されたので、残すと元のファイルを開いたときに「元より新しい」
    /// として新しいファイルの内容を復元候補に出してしまう。
    pub(crate) fn clear_stale_autosave_after_save(&mut self, saved_path: &Path, previous_path: Option<&Path>) {
        let mut stale: Vec<PathBuf> = vec![common::recovery::sidecar_for(saved_path)];
        if let Some(prev) = previous_path.filter(|p| *p != saved_path) {
            stale.push(common::recovery::sidecar_for(prev));
        }
        if let Some(dir) = self.ui_prefs.app_dirs.as_ref().map(|d| d.recovery_dir()) {
            stale.push(common::recovery::recovery_path_for(&dir, self.cur.song_doc.unsaved.id()));
        }
        for p in stale {
            Self::remove_autosave_file(&p, "stale autosave after save");
            self.forget_recovery_candidate(&p);
        }
        // 次の autosave までの 60s タイマーを reset (= save 直後に即書き戻さない)。
        self.cur.song_doc.last_autosave = std::time::Instant::now();
    }

    /// ダーティーガードで「保存せず続行/終了」 (discard) を選んだとき、
    /// 破棄する **現プロジェクト** の autosave を消す。 `maybe_autosave` が書く 2 箇所
    /// (file_path Some なら sidecar、 加えて session recovery file) を両方消し、
    /// `recovery_candidates` からも除く。 これをしないと、 同じ file を開き直したとき
    /// (`action_open_path` の sidecar 検出) や次回起動時の recovery scan で、
    /// 「破棄したはずの未保存変更を復元しますか？」 という矛盾した modal が出る。
    /// `clear_stale_autosave_after_save` の discard 版 (save 成功でなく明示破棄が trigger、
    /// untitled = file_path None も session file だけ掃除する)。
    pub(crate) fn discard_current_autosave(&mut self) {
        let mut stale: Vec<PathBuf> = Vec::new();
        if let Some(orig) = self.cur.song_doc.file_path.as_ref() {
            stale.push(common::recovery::sidecar_for(orig));
        }
        if let Some(dir) = self.ui_prefs.app_dirs.as_ref().map(|d| d.recovery_dir()) {
            stale.push(common::recovery::recovery_path_for(&dir, self.cur.song_doc.unsaved.id()));
        }
        for p in stale {
            Self::remove_autosave_file(&p, "autosave of discarded project");
            self.forget_recovery_candidate(&p);
        }
    }

    /// sidecar autosave が元 `.daw` より新しい (= 前回 unclean exit 時の未保存
    /// 変更を表す) かを mtime で判定する。 どちらかの mtime が取れない場合は
    /// 安全側に倒して `true` (= 候補に出して user 判断に委ねる) を返す。
    pub(crate) fn recovery_sidecar_is_newer(sidecar: &Path, daw: &Path) -> bool {
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        match (mtime(sidecar), mtime(daw)) {
            (Some(s), Some(d)) => s > d,
            _ => true,
        }
    }

    /// `daw` を開いた直後: 前回のセッションが正常終了せずに残した控えを復旧の一覧に出す。
    ///
    /// 控えは先に退避する (`common::recovery::kept_sidecar_for`)。sidecar の名前のままだと、選ばずに
    /// 作業を続けたときに、開いた文書の autosave が上書きし、保存 / 閉じる / 終了が消してしまう。
    /// 退避した控えは復元か破棄を選ぶまで残り、開くたびに一覧へ出る。
    pub(crate) fn list_sidecars_of_opened(&mut self, daw: &Path) {
        let mut found = common::recovery::scan_kept_sidecars(daw);
        let sidecar = common::recovery::sidecar_for(daw);
        if sidecar.exists() {
            // sidecar が .daw より新しいときだけ復元候補に出す。 古い
            // (= 保存後の消し損ね / unclean exit 残骸) は stale なので
            // 提示せず掃除する (delete-on-save の取りこぼし救済)。
            if Self::recovery_sidecar_is_newer(&sidecar, daw) {
                found.push(self.set_sidecar_aside(sidecar, daw));
            } else {
                Self::remove_autosave_file(&sidecar, "stale sidecar autosave (not newer than saved file)");
            }
        }
        for path in found {
            tracing::info!(path = %path.display(), "unresolved sidecar autosave found on open");
            self.add_recovery_candidate(path);
        }
    }

    fn add_recovery_candidate(&mut self, path: PathBuf) {
        if !self.ui_ephemeral.recovery_candidates.iter().any(|c| is_same_file(c, &path)) {
            self.ui_ephemeral.recovery_candidates.push(path);
        }
        self.ui_ephemeral.show_recovery_modal = true;
    }

    /// 既に開いているファイルをまた開こうとしたとき: まだ選んでいない控えがあれば一覧を出し直す
    /// (ディスクは見ない — sidecar は今開いている文書の現役の autosave)。
    pub(crate) fn show_unresolved_sidecars_of_cur(&mut self) {
        let Some(daw) = self.cur.song_doc.file_path.as_deref() else {
            return;
        };
        let of_cur = |c: &PathBuf| {
            common::recovery::original_file_for_sidecar(c).is_some_and(|original| is_same_file(&original, daw))
        };
        if self.ui_ephemeral.recovery_candidates.iter().any(of_cur) {
            self.ui_ephemeral.show_recovery_modal = true;
        }
    }

    /// 控えを退避し、候補にする path を返す。改名できなければ元の名前のまま候補にし、その行に理由を出す
    /// (そのまま作業を続けると autosave / 保存が消すので、黙って進めない)。
    fn set_sidecar_aside(&mut self, sidecar: PathBuf, daw: &Path) -> PathBuf {
        let kept = common::recovery::kept_sidecar_for(daw);
        match crate::autosave_writer::writer().rename(&sidecar, &kept) {
            Ok(()) => kept,
            Err(e) => {
                self.report_recovery_failure(sidecar.clone(), "退避", &e.into());
                sidecar
            }
        }
    }

    /// アクティブなタブに未保存の作業があれば、復元で置き換える前に退避して候補に加える (続けて別の控えを
    /// 復元しても、先に復元したものや開いてからの作業が消えない)。書けなければ `Err` (復元しない)。
    fn keep_unsaved_work_before_restore(&mut self) -> anyhow::Result<()> {
        let Some(daw) = self.cur.song_doc.file_path.clone().filter(|_| self.cur.song_doc.is_dirty()) else {
            return Ok(());
        };
        self.settle_unsaved_place_of_saved_doc().context("今の未保存の作業の素材を残せません")?;
        let kept = common::recovery::kept_sidecar_for(&daw);
        let content = self.autosave_content();
        crate::autosave_writer::writer()
            .write_now(&kept, content)
            .context("今の未保存の作業を退避できません")?;
        self.add_recovery_candidate(kept);
        Ok(())
    }

    /// 復元した控え `restored` を、復元先 `daw` の現役の autosave にする (以後の autosave / 保存 / 破棄が扱う)。
    /// 失敗したら退避したまま残る (次に開いたときにまた一覧に出るだけで、失われない)。
    fn adopt_restored_sidecar(restored: &Path, daw: &Path) {
        let sidecar = common::recovery::sidecar_for(daw);
        if restored == sidecar {
            return;
        }
        // 時刻は今 (`.daw` の時刻が進んでいればその後) にする: 退避した後に `.daw` を保存していると控えの方が古く、
        // 復元の直後に落ちたとき、次に開いた側が「保存より古い」と見て消してしまう。
        let after_daw = std::fs::metadata(daw)
            .and_then(|m| m.modified())
            .map_or(std::time::UNIX_EPOCH, |saved| saved + std::time::Duration::from_secs(2));
        let now = std::time::SystemTime::now().max(after_daw);
        let adopted = std::fs::File::options()
            .write(true)
            .open(restored)
            .and_then(|f| f.set_modified(now))
            .and_then(|()| crate::autosave_writer::writer().rename(restored, &sidecar));
        if let Err(e) = adopted {
            tracing::warn!(error = ?e, path = %restored.display(), "failed to adopt the restored sidecar autosave");
        }
    }

    /// Recovery modal で「復元」 を押した処理。 sidecar 形式 (`<x>.daw[.<id>].autosave.daw`)
    /// なら元 `<x>.daw` を file_path にセット、 recovery_dir 内 (`<uuid>.autosave.daw`)
    /// なら file_path = None (新規プロジェクト扱い、 ユーザーが Save As)。
    ///
    /// recovery_dir 内のものは **その id ごと** 引き継ぐ: 復元前に取り込んだ素材はその id の
    /// 置き場 (`crate::unsaved_place`) にあり、 以後の autosave も同じファイルへ書く。 どちらの
    /// 形でも autosave ファイルは消さない (退避した sidecar は元の名前に戻す、[`Self::adopt_restored_sidecar`]) — 復元した中身は保存先にまだ書かれていないので、
    /// 保存 / 破棄 / 閉じるまではそれが唯一の控え (復元直後に落ちてもまた復元できる)。 同じ理由で
    /// 復元した文書は未保存 (`*`) にする — clean にすると確認なしで閉じられ、 控えごと消える。
    ///
    /// 候補が残っている間は modal を出したままにする (別のタブへ復元すると、タブの切り替えが畳む)。
    pub(crate) fn restore_recovery(&mut self, autosave_path: PathBuf) {
        // 前の復元が plugin の state を待っている間の連打は数えない。
        let waiting = |r: &PendingStateRequest| matches!(r, PendingStateRequest::RestoreRecovery(_));
        if !self.cur.pipc.pending_state_queue.iter().any(waiting) {
            self.restore_recovery_with(autosave_path, false);
        }
    }

    /// `PendingStateRequest::RestoreRecovery` の応答: 最新の state は live の Song に書き戻してある。
    pub(crate) fn finish_plugin_state_for_restore(&mut self, path: PathBuf, states: &[common::protocol::SlotState]) {
        // 待っている間に破棄された。
        if !self.ui_ephemeral.recovery_candidates.contains(&path) {
            return;
        }
        // 待っている間に別のタブへ移っていても、復元先のタブを前に出す。
        self.activate_visited_tab();
        // plugin が報告しない変更も、置き換える前に残す対象にする。
        if !self.cur.song_doc.is_dirty() {
            self.finish_unreported_check(states);
        }
        self.restore_recovery_with(path, true);
    }

    /// `state_is_fresh` = 復元先のタブの plugin state を取り直した後か。
    fn restore_recovery_with(&mut self, autosave_path: PathBuf, state_is_fresh: bool) {
        let restored = self.try_restore_recovery(&autosave_path, state_is_fresh);
        // 残りの候補も、state を待っている間も出したままにする (無くなれば下で閉じる)。
        self.ui_ephemeral.show_recovery_modal = true;
        match restored {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                self.report_recovery_failure(autosave_path, "復元", &e);
                return;
            }
        }
        self.forget_recovery_candidate(&autosave_path);
        tracing::info!(
            recovered_to = ?self.cur.song_doc.file_path,
            "recovery restored"
        );
    }

    /// `Ok(false)` = 復元先のタブの plugin state を取り直してからやり直す ([`Self::finish_plugin_state_for_restore`])。
    fn try_restore_recovery(&mut self, autosave_path: &Path, state_is_fresh: bool) -> anyhow::Result<bool> {
        let loaded = common::project::load_project(autosave_path)?;
        let restore_to = common::recovery::original_file_for_sidecar(autosave_path);
        // 置き場を引き継げるか (別の daw_gui が先に復元していないか) を、何かを壊す前に確かめる。
        let adopted = self.adopt_recovery_place(autosave_path, restore_to.is_none())?;
        // `docs/plan_project_tabs.md` §5.4: Open と同じ規則 — **同じファイルを 2 つのタブで
        // 開かない** (開くと互いに上書きし合う)。sidecar の復元先は元の .daw なので、
        // それを開いているタブがあればそこへ復元する。
        if let Some(key) = restore_to.as_deref().and_then(|p| self.tab_with_path(p)) {
            self.switch_tab(key);
            // 書き出し中は state を取り直せず、曲も置き換えられない。
            anyhow::ensure!(!self.export_or_analysis_busy(), "書き出し中は、開いているプロジェクトへ復元できません");
            // plugin の窓の中の変更は Song の blob にまだ無い。置き換えると plugin ごと消えるので先に取り直す。
            if !state_is_fresh && self.ipc.plugin_tx.is_some() && self.song_has_plugin() {
                self.enqueue_state_request(PendingStateRequest::RestoreRecovery(autosave_path.to_path_buf()));
                return Ok(false);
            }
            self.keep_unsaved_work_before_restore()?;
        } else if !self.cur_tab_is_pristine() && self.new_tab().is_none() {
            // pristine な Untitled ならそこへ、そうでなければ新しいタブへ。開けない理由は `new_tab` が status に出す。
            anyhow::bail!(self.ui_ephemeral.status_message.clone());
        }
        // 開くのと同じ据え方 (旧 plugin 実体・editor 窓・GUI cache の破棄、表示状態の復元、読み込めなかったものの
        // 一覧)。復元した中身は未保存なので `*` を付ける。
        let notes = [
            super::project::orphans_note(&loaded.repairs.orphans),
            super::project::lyrics_changed_note(loaded.lyrics_changed),
        ];
        self.install_song(loaded, restore_to.clone(), adopted, true);
        let notes: Vec<String> = notes.into_iter().flatten().collect();
        if !notes.is_empty() {
            self.set_status_beside_takes(notes.join(" — "));
        }
        if let Some(daw) = restore_to {
            Self::adopt_restored_sidecar(autosave_path, &daw);
        }
        Ok(true)
    }

    /// recovery_dir 内の `<id>.autosave.daw` (`untitled`) なら、その id の置き場を引き継ぐ。
    /// sidecar は `Ok(None)` (印のある置き場を `install_song` が引き継ぐ)。per-user データフォルダ無しも `Ok(None)`。
    /// 別のプロセスが使用中などで引き継げなければ `Err`。
    fn adopt_recovery_place(
        &self,
        autosave_path: &Path,
        untitled: bool,
    ) -> anyhow::Result<Option<crate::unsaved_place::UnsavedPlace>> {
        let id = common::recovery::DocId::of_recovery_file(autosave_path).filter(|_| untitled);
        let (Some(id), Some(dirs)) = (id, self.ui_prefs.app_dirs.as_ref()) else {
            return Ok(None);
        };
        Ok(Some(crate::unsaved_place::UnsavedPlace::adopt(dirs, id)?))
    }

    /// Recovery modal で「破棄」 を押した処理。 file 削除 + candidates から外す。
    /// recovery_dir 内のもの (`<id>.autosave.daw`) は、その id の未保存の置き場も、印の付いた曲が要らなければ消す。
    pub(crate) fn discard_recovery(&mut self, autosave_path: PathBuf) {
        if let Err(e) = Self::try_remove_autosave_file(&autosave_path, "recovery file") {
            self.report_recovery_failure(autosave_path, "破棄", &e.into());
            return;
        }
        if let (Some(id), Some(dirs)) = (
            common::recovery::DocId::of_recovery_file(&autosave_path),
            self.ui_prefs.app_dirs.as_ref(),
        ) {
            let left = crate::unsaved_place::remove_unowned(dirs, id);
            self.report_unfinished_takes(&left);
        }
        self.forget_recovery_candidate(&autosave_path);
    }

    /// アプリ終了の完了時 (`finish_shutdown`) に呼ぶ cleanup。 **全タブ** の文書が per-user
    /// データフォルダに持つもの (recovery_dir の autosave / sidecar / 印の付いた曲が要らない未保存の置き場) を削除。
    /// 無ければ no-op。 削除失敗は warn でログのみ (残った置き場は次の起動の掃除が拾う)。
    /// 次の起動へ持ち越すタブ (`handler::hold_over`) のものは残す — それが持ち越しの実体。
    pub fn on_shutdown(&mut self) {
        // 書きかけの autosave を書き切らせてから消す (一時ファイルへの書き込みは鍵の外なので、待たずに process が
        // 終わると `.partial` が置き場に残る)。終了中は新しい autosave を出さない (`handle_event` の gate)。
        crate::autosave_writer::writer().wait_idle();
        let dirs = self.ui_prefs.app_dirs.clone();
        for ps in std::iter::once(&mut self.cur).chain(&mut self.tabs.parked) {
            if !Self::is_held_over(ps) {
                Self::retire_doc_files(dirs.as_ref(), ps);
            }
        }
    }

    /// アクティブなタブの文書のファイルを削除する (タブを閉じるとき)。
    pub(crate) fn remove_recovery_files_of_cur(&mut self) {
        let dirs = self.ui_prefs.app_dirs.clone();
        Self::retire_doc_files(dirs.as_ref(), &mut self.cur);
    }

    fn retire_doc_files(dirs: Option<&common::app_dirs::AppDirs>, ps: &mut ProjectState) {
        ps.recording.retire_unwritten_takes();
        // sidecar (file_path が Some なら)。置き場より先 — 残っていると、置き場をまだ要るとみなす。
        if let Some(orig) = ps.song_doc.file_path.as_ref() {
            Self::remove_autosave_file(&common::recovery::sidecar_for(orig), "sidecar on shutdown");
        }
        // 自セッションの recovery_dir file と未保存の置き場
        if let Some(dirs) = dirs {
            Self::retire_unsaved_storage(dirs, &mut ps.song_doc);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use common::model::Song;
    use common::recovery::{scan_kept_sidecars, sidecar_for};

    use crate::app::{AppData, AppEvent};
    use crate::shutdown::QuitRequest;
    use crate::test_support::headless_app_with_data_root;

    fn write_song(path: &Path, bpm: f32) {
        common::project::save(path, &Song { bpm, ..Song::default() }).unwrap();
    }

    /// 保存済みの `song.daw` (bpm 100) と、落ちた前回が残した控え (bpm 133)。
    fn crashed_project(dir: &Path) -> PathBuf {
        let daw = dir.join("song.daw");
        write_song(&daw, 100.0);
        write_song(&sidecar_for(&daw), 133.0);
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options().write(true).open(sidecar_for(&daw)).unwrap().set_modified(later).unwrap();
        daw
    }

    fn open(data: &Path, daw: &Path) -> AppData {
        let mut app = headless_app_with_data_root(data);
        app.handle_event(AppEvent::OpenRecent(daw.to_path_buf()));
        assert_eq!(app.cur.song_doc.file_path.as_deref(), Some(daw));
        app
    }

    fn bpm_of(path: &Path) -> f32 {
        common::project::load_project(path).unwrap().song.bpm
    }

    /// 選ばずに閉じて作業を続けても、autosave・保存・終了のどれも控えに触れず、次に開いたときにまた出る。
    #[test]
    fn an_unresolved_sidecar_survives_autosave_save_and_quit() {
        let tmp = tempfile::tempdir().unwrap();
        let daw = crashed_project(tmp.path());
        let mut app = open(&tmp.path().join("appdata"), &daw);
        let kept = app.ui_ephemeral.recovery_candidates.clone();
        assert_eq!(kept.len(), 1);
        assert!(app.ui_ephemeral.show_recovery_modal);
        app.handle_event(AppEvent::RecoveryDismiss);

        app.edit_song(|song| song.bpm = 71.0);
        app.write_autosave();
        crate::autosave_writer::writer().wait_idle();
        assert_eq!((bpm_of(&sidecar_for(&daw)), bpm_of(&kept[0])), (71.0, 133.0));

        app.handle_event(AppEvent::Save);
        assert_eq!((bpm_of(&daw), sidecar_for(&daw).exists()), (71.0, false));
        app.handle_event(AppEvent::Quit(QuitRequest::USER));
        app.poll_shutdown();
        assert!(app.shutdown.is_finished());
        drop(app);

        let app = open(&tmp.path().join("appdata"), &daw);
        assert_eq!(app.ui_ephemeral.recovery_candidates, kept);
        assert!(app.ui_ephemeral.show_recovery_modal);
        assert_eq!(bpm_of(&kept[0]), 133.0);
    }

    /// 復元した控えは現役の autosave に戻る。先に `.daw` を保存していても、復元の直後に落ちたらまた候補に出る。
    #[test]
    fn a_restored_sidecar_becomes_the_live_autosave_again() {
        let tmp = tempfile::tempdir().unwrap();
        let daw = crashed_project(tmp.path());
        let mut app = open(&tmp.path().join("appdata"), &daw);
        let kept = app.ui_ephemeral.recovery_candidates[0].clone();
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        std::fs::File::options().write(true).open(&kept).unwrap().set_modified(old).unwrap();

        app.handle_event(AppEvent::RecoveryRestore(kept.clone()));
        assert_eq!((app.cur.song_doc.song().bpm, app.tabs.len()), (133.0, 1));
        assert!(app.cur.song_doc.is_dirty() && !app.ui_ephemeral.show_recovery_modal);
        assert!(!kept.exists() && bpm_of(&sidecar_for(&daw)) == 133.0);
        assert!(AppData::recovery_sidecar_is_newer(&sidecar_for(&daw), &daw));

        app.handle_event(AppEvent::Save);
        assert!(!sidecar_for(&daw).exists() && scan_kept_sidecars(&daw).is_empty());
        assert_eq!(bpm_of(&daw), 133.0);
    }

    /// 破棄した控えは消え、次に開いても出ない。
    #[test]
    fn a_discarded_sidecar_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let daw = crashed_project(tmp.path());
        let mut app = open(&tmp.path().join("appdata"), &daw);
        let kept = app.ui_ephemeral.recovery_candidates[0].clone();
        app.handle_event(AppEvent::RecoveryDiscard(kept.clone()));
        assert!(!kept.exists() && !app.ui_ephemeral.show_recovery_modal);
        drop(app);
        let app = open(&tmp.path().join("appdata"), &daw);
        assert!(app.ui_ephemeral.recovery_candidates.is_empty());
    }

    /// 開いてからの未保存の作業も、先に復元した控えも、別の控えの復元で消えない (候補に残る)。
    #[test]
    fn restoring_over_unsaved_work_keeps_that_work_as_a_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let daw = crashed_project(tmp.path());
        let mut app = open(&tmp.path().join("appdata"), &daw);
        let crashed = app.ui_ephemeral.recovery_candidates[0].clone();
        app.edit_song(|song| song.bpm = 71.0);

        app.handle_event(AppEvent::RecoveryRestore(crashed));
        assert_eq!(app.cur.song_doc.song().bpm, 133.0);
        let mine = app.ui_ephemeral.recovery_candidates.clone();
        assert_eq!((mine.len(), bpm_of(&mine[0])), (1, 71.0));
        assert!(app.ui_ephemeral.show_recovery_modal);

        app.handle_event(AppEvent::RecoveryRestore(mine[0].clone()));
        assert_eq!(app.cur.song_doc.song().bpm, 71.0);
        let first = app.ui_ephemeral.recovery_candidates.clone();
        assert_eq!((first.len(), bpm_of(&first[0])), (1, 133.0));

        // 閉じた一覧は、同じファイルをまた開こうとすると出る。
        app.handle_event(AppEvent::RecoveryDismiss);
        app.handle_event(AppEvent::OpenRecent(daw.clone()));
        assert!(app.ui_ephemeral.show_recovery_modal && app.tabs.len() == 1);
    }
}
