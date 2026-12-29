//! handler::hold_over — 一度も保存していないプロジェクトを、終了のときに保存を聞かずに次の起動へ持ち越す。
//!
//! 持ち越しの実体は autosave と同じもの (`recovery/<id>.autosave.daw` と、その id の未保存の置き場
//! `crate::unsaved_place`)。違いは 2 つだけ:
//! - **終了のとき**: 消さずに最新の中身で書き直し、id を一覧 (`common::recovery::write_held_over`) に書く。
//!   書けなかったタブは、今までどおり確認モーダルで聞く (黙って失わない)。
//! - **次の起動**: 一覧にある id は聞かずに開き直す ([`AppData::reopen_held_over_docs`])。一覧に無い
//!   recovery file は落ちた後の残りなので、今までどおり復旧の一覧が聞く。
//!
//! 保存済みのプロジェクトの未保存の変更は、今までどおり確認モーダルで聞く (持ち越さない)。

use anyhow::Context as _;
use common::protocol::ProjectKey;

use crate::app_types::DirtyGuardAction;
use crate::handler::last_settings::OldSettings;
use crate::shutdown::QuitRequest;
use crate::state::{AppData, ProjectState};

/// いまの終了の確認の中での、このタブの持ち越しの扱い。終了要求のたびに全タブで `Undecided` に戻す。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum QuitHold {
    #[default]
    Undecided,
    /// 保存を聞かずに次の起動へ持ち越す。`fetches` = そのために plugin の設定を取り直した回数。
    Held { fetches: u8 },
    /// 持ち越しを書けなかった・プラグインの設定を取れなかった。このタブは確認モーダルで聞く。
    Failed,
    /// 「保存して終了」で保存したが、最新の設定は入っていない。もう聞かずに終わり、次の起動で知らせる。`content` は
    /// `Discarded` と同じ。
    SavedWithOldSettings { old: OldSettings, content: (u64, u64) },
    /// 「保存せず終了」と答えた。`content` = そのときの中身の印 (その後に変えたら、もう一度聞く)。未保存の印と控えは、
    /// 本当に終わるときに捨てる ([`AppData::drop_discarded_docs`]) — ほかのタブの確認で取りやめるかもしれない。
    Discarded { content: (u64, u64) },
}

/// 持ち越しのために設定を取り直す回数の上限 (取り直すたびに変わる・受け取りの途中の plugin)。
const MAX_FETCHES: u8 = 3;

/// plugin の state の応答を待つ間の status (応答はふつう数 ms。host が詰まっていると watchdog まで待つので、
/// 終了が効いていないように見せない)。
pub(crate) const FETCHING_PLUGIN_STATE: &str = "終了の前にプラグインの状態を取得しています…";

impl AppData {
    /// アクティブなタブは終了のときに持ち越せるか: 保存先が無く、書く場所 (per-user データフォルダ) があり、
    /// この終了の中で書くのに失敗していない。
    #[must_use]
    pub(crate) fn can_hold_over(&self) -> bool {
        self.ui_prefs.app_dirs.is_some()
            && self.cur.song_doc.file_path.is_none()
            && self.cur.pipc.quit_hold != QuitHold::Failed
    }

    /// このタブは持ち越すと決まっているか (決めた後に保存された / clean に戻ったものは外れる)。
    #[must_use]
    pub(crate) fn is_held_over(ps: &ProjectState) -> bool {
        matches!(ps.pipc.quit_hold, QuitHold::Held { .. }) && ps.song_doc.file_path.is_none() && ps.song_doc.is_dirty()
    }

    /// この終了の確認の中で「保存せず終了」と答えたタブか。
    pub(crate) fn discarded_on_quit(ps: &ProjectState) -> bool {
        matches!(ps.pipc.quit_hold, QuitHold::Discarded { content } if content == ps.song_doc.content_mark())
    }

    /// 終了の確認に、もう答えたタブか。
    #[must_use]
    pub(crate) fn answered_on_quit(ps: &ProjectState) -> bool {
        Self::discarded_on_quit(ps) || Self::saved_with_old_settings(ps).is_some()
    }

    /// 「保存せず終了」と答えたタブの、未保存の印と控えを捨てる。ここから先は、終わるのを取りやめない。
    pub(crate) fn drop_discarded_docs(&mut self) {
        self.for_each_tab(|app| {
            if Self::discarded_on_quit(&app.cur) {
                app.discard_current_autosave();
                app.cur.song_doc.mark_saved();
            }
        });
    }

    /// 「保存して終了」で保存し終えていて、終了の前にもう聞かないタブか。
    #[must_use]
    pub(crate) fn saved_with_old_settings(ps: &ProjectState) -> Option<&OldSettings> {
        match &ps.pipc.quit_hold {
            QuitHold::SavedWithOldSettings { old, content } if *content == ps.song_doc.content_mark() => Some(old),
            _ => None,
        }
    }

    /// 終了の確認の中で、未保存の Untitled に当たった ([`Self::request_guarded_action`])。聞かずに持ち越すと
    /// 決めて終了を続ける。plugin があれば、先に state を取り直す (保存と同じ — 窓の中の変更は Song に入って
    /// おらず、変更を報告しない plugin もある)。応答の後で待ち行列の再評価がここへ戻る。その間に変わった分は
    /// 取り直し、それでも窓で変えた設定を取れなければ、保存済みのプロジェクトと同じく聞く。
    pub(crate) fn hold_over_on_quit(&mut self, action: DirtyGuardAction) {
        let fetches = if let QuitHold::Held { fetches } = self.cur.pipc.quit_hold { fetches } else { 0 };
        let due = fetches == 0 || (fetches < MAX_FETCHES && self.cur.song_doc.plugin_edits.any_wants_autosave());
        self.cur.pipc.quit_hold = QuitHold::Held { fetches: fetches + 1 };
        if due && self.song_has_plugin() {
            if self.ipc.plugin_tx.is_some() && !self.export_or_analysis_busy() {
                self.cur.pipc.guard_pending_action = Some(action);
                self.ui_ephemeral.status_message = self.waiting_note(FETCHING_PLUGIN_STATE);
                self.request_plugin_state_for_autosave();
                self.refresh_answer_wait(std::time::Instant::now());
                return;
            }
            // 取り直せない (host が居ない / 終了で止める書き出しの途中)。
            self.count_all_as_changed();
        }
        self.end_waiting_note(FETCHING_PLUGIN_STATE);
        if self.refuse_hold_over_without_settings() {
            self.request_guarded_action(action);
        } else {
            self.perform_guard_action(action);
        }
    }

    /// 窓で変えた設定を取れていない plugin があれば、このタブは持ち越さずに聞く。戻り値 = 持ち越さないか。
    pub(crate) fn refuse_hold_over_without_settings(&mut self) -> bool {
        let Some(names) = self.stale_plugin_names() else { return false };
        self.cur.pipc.quit_hold = QuitHold::Failed;
        self.ui_ephemeral.status_message = format!("次回の起動へ持ち越せません: {names} の、今の設定を取れません");
        true
    }

    /// 新しい終了の確認を始める: 前回の持ち越しの扱いを全タブで忘れる。
    pub(crate) fn reset_held_over(&mut self) {
        self.for_each_tab(|app| app.cur.pipc.quit_hold = QuitHold::Undecided);
    }

    /// 全タブの確認が済んだ後、終了シーケンスへ入る直前 ([`Self::continue_quit`]): 持ち越すタブの最新の中身と
    /// 一覧を書き切る (子プロセスの exit を待つ間に OS に強制終了されても、次の起動で開き直せる)。
    ///
    /// 書けなかったタブがあれば、そのタブを確認モーダルに回して `false` (終了へ進まない)。
    pub(crate) fn write_held_over_docs(&mut self, req: QuitRequest) -> bool {
        let held: Vec<ProjectKey> =
            self.tabs.order.iter().copied().filter(|k| self.tab(*k).is_some_and(Self::is_held_over)).collect();
        let mut ids = Vec::with_capacity(held.len());
        for key in held {
            match self.with_project(key, Self::write_held_over_doc) {
                Some(Ok(id)) => ids.push(id),
                Some(Err(e)) => {
                    tracing::warn!(error = %format!("{e:#}"), project = key.0, "cannot hold an unsaved project over; asking instead");
                    self.switch_tab(key);
                    self.cur.pipc.quit_hold = QuitHold::Failed;
                    self.ui_ephemeral.status_message = format!("次回の起動へ持ち越せません: {e:#}");
                    self.request_guarded_action(DirtyGuardAction::Quit(req));
                    return false;
                }
                None => {}
            }
        }
        // 一覧を書けなくても中身は書けている: 次の起動では復旧の一覧が聞く。
        if let Some(dir) = self.ui_prefs.app_dirs.as_ref().map(|d| d.recovery_dir())
            && let Err(e) = common::recovery::write_held_over(&dir, &ids)
        {
            tracing::warn!(error = ?e, "failed to write the held-over list");
        }
        if !self.write_quit_notes(req) {
            return false;
        }
        if !ids.is_empty() {
            tracing::info!(count = ids.len(), "held unsaved projects over to the next launch");
        }
        true
    }

    /// 設定が古いまま保存して終わる曲を、次の起動で知らせるために書く。書けなければ、いま知らせて聞き直し、`false`。
    fn write_quit_notes(&mut self, req: QuitRequest) -> bool {
        let old = |ps: &ProjectState| Self::saved_with_old_settings(ps).map(OldSettings::on_next_launch);
        let notes: Vec<(ProjectKey, String)> =
            self.tabs.order.iter().filter_map(|&key| Some((key, old(self.tab(key)?)?))).collect();
        let dir = self.ui_prefs.app_dirs.as_ref().map(|d| d.recovery_dir());
        let texts: Vec<String> = notes.iter().map(|(_, text)| text.clone()).collect();
        let written = match dir {
            Some(dir) => common::recovery::write_quit_notes(&dir, &texts).map_err(|e| format!("{e:#}")),
            None => Err("データフォルダがありません".into()),
        };
        let (Err(error), Some(&(key, _))) = (written, notes.first()) else { return true };
        tracing::warn!(%error, ?notes, "failed to write the notes for the next launch; telling now");
        self.switch_tab(key);
        self.cur.pipc.quit_hold = QuitHold::Failed;
        self.count_all_as_changed();
        self.ui_ephemeral.status_message = format!("次の起動では知らせられません ({error}): {}", texts.join(" — "));
        self.request_guarded_action(DirtyGuardAction::Quit(req));
        false
    }

    /// アクティブなタブの中身を、その文書の recovery file へ呼んだスレッドで書き切る。
    fn write_held_over_doc(&mut self) -> anyhow::Result<common::recovery::DocId> {
        self.end_param_recordings();
        let dir = self.ui_prefs.app_dirs.as_ref().context("per-user データフォルダがありません")?.recovery_dir();
        common::recovery::ensure_recovery_dir(&dir).with_context(|| format!("{} を作れません", dir.display()))?;
        let id = self.cur.song_doc.unsaved.id();
        let path = common::recovery::recovery_path_for(&dir, id);
        let content = self.autosave_content();
        crate::autosave_writer::writer().write_now(&path, content)?;
        Ok(id)
    }

    /// 起動時: 前回の終了で持ち越した未保存のプロジェクトを、聞かずにタブへ開き直す (並び順のまま)。
    /// 中身は復旧と同じ経路 ([`Self::restore_recovery`]) で開くので、未保存の印が付き、控えも残る。
    /// 開けなかったものは復旧の一覧に残る。前回の終了の知らせもここで出す。
    pub fn reopen_held_over_docs(&mut self) {
        let Some(dir) = self.ui_prefs.app_dirs.as_ref().map(|d| d.recovery_dir()) else {
            return;
        };
        let (mut reopened, mut failed) = (0, 0);
        for id in common::recovery::take_held_over(&dir) {
            let path = common::recovery::recovery_path_for(&dir, id);
            // 手で消されたものは飛ばす。
            if !self.ui_ephemeral.recovery_candidates.contains(&path) {
                continue;
            }
            self.restore_recovery(path.clone());
            if self.ui_ephemeral.recovery_candidates.contains(&path) {
                failed += 1;
            } else {
                reopened += 1;
            }
        }
        if reopened + failed > 0 {
            tracing::info!(reopened, failed, "reopened held-over unsaved projects");
        }
        // 開けなかったものがあれば、その理由 (`restore_recovery` の status) を残す。
        if reopened > 0 && failed == 0 {
            self.set_status_beside_takes(format!("前回保存しなかったプロジェクトを開き直しました ({reopened} 件)"));
        }
        let notes = common::recovery::take_quit_notes(&dir);
        if !notes.is_empty() {
            tracing::warn!(?notes, "the last quit left notes");
            // 長いと端で切れるので、開き直した件数より先に出す。
            let opened = std::mem::replace(&mut self.ui_ephemeral.status_message, notes.join(" — "));
            self.append_status(&opened);
        }
    }
}

#[cfg(test)]
mod tests {
    use common::recovery::recovery_path_for;

    use crate::app::{AppEvent, DirtyGuardAction};
    use crate::shutdown::QuitRequest;
    use crate::test_support::headless_app_with_data_root;

    /// 未保存の Untitled は聞かずに終了し、次の起動で同じ中身のタブが未保存の印付きで開く。保存済みの
    /// プロジェクトの未保存の変更は今までどおり聞き、持ち越さない。
    #[test]
    fn unsaved_untitled_is_held_over_and_reopened_without_asking() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("appdata");
        let mut app = headless_app_with_data_root(&data);
        let recovery = app.ui_prefs.app_dirs.as_ref().unwrap().recovery_dir();
        // タブ 1: Untitled を編集。タブ 2: 保存済みのプロジェクトを編集。タブ 3: Untitled を編集。
        app.edit_song(|song| song.bpm = 133.0);
        let first = app.cur.song_doc.unsaved.id();
        app.new_tab().unwrap();
        app.cur.song_doc.file_path = Some(tmp.path().join("saved.daw"));
        app.edit_song(|song| song.bpm = 99.0);
        app.new_tab().unwrap();
        app.edit_song(|song| song.bpm = 71.0);
        let third = app.cur.song_doc.unsaved.id();

        app.handle_event(AppEvent::Quit(QuitRequest::USER));
        assert_eq!(
            app.ui_ephemeral.dirty_guard,
            Some(DirtyGuardAction::Quit(QuitRequest::USER)),
            "聞くのは保存済みのプロジェクトだけ"
        );
        assert!(app.cur.song_doc.file_path.is_some());
        app.handle_event(AppEvent::DirtyGuardDiscard);
        assert!(app.shutdown.is_shutting_down(), "Untitled は聞かずに終了へ進む");
        app.poll_shutdown();
        assert!(app.shutdown.is_finished());
        assert!(recovery_path_for(&recovery, first).exists() && recovery_path_for(&recovery, third).exists());
        drop(app);

        let mut app = headless_app_with_data_root(&data);
        app.reopen_held_over_docs();
        let bpms: Vec<f32> =
            app.tabs.order.clone().into_iter().map(|k| app.tab(k).unwrap().song_doc.song().bpm).collect();
        assert_eq!(bpms, [133.0, 71.0], "並び順のまま、持ち越したものだけ");
        assert!(app.tabs.order.clone().into_iter().all(|k| app.tab(k).unwrap().song_doc.is_dirty()));
        assert_eq!(app.cur.song_doc.unsaved.id(), third, "id ごと引き継ぐ");
        assert!(!app.ui_ephemeral.show_recovery_modal && app.ui_ephemeral.recovery_candidates.is_empty());

        // 開き直した後に落ちた (一覧は消えている): 残った控えは復旧の一覧が聞く。
        drop(app);
        let mut app = headless_app_with_data_root(&data);
        app.reopen_held_over_docs();
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.ui_ephemeral.recovery_candidates.len(), 2);
        assert!(app.ui_ephemeral.show_recovery_modal);
    }

    /// 新しい版で書かれた控えは、版の違いを理由に出して候補もファイルも残す (この版が知らない variant が
    /// 入っていても、deserialize の失敗ではなく版の違いとして)。
    #[test]
    fn recovery_from_a_newer_version_stays_listed_with_the_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let recovery = common::app_dirs::AppDirs::under(tmp.path().to_path_buf()).recovery_dir();
        std::fs::create_dir_all(&recovery).unwrap();
        let path = recovery_path_for(&recovery, common::recovery::DocId::new());
        std::fs::write(&path, r#"{"version": 9999, "song": {"tracks": [{"devices": [{"FromTheFuture": {}}]}]}}"#).unwrap();

        let mut app = headless_app_with_data_root(tmp.path());
        app.handle_event(AppEvent::RecoveryRestore(path.clone()));
        let reason = app.ui_ephemeral.recovery_failures.get(&path).expect("理由を modal に渡す");
        assert!(reason.contains("9999"), "{reason}");
        assert!(app.ui_ephemeral.show_recovery_modal && app.ui_ephemeral.recovery_candidates.contains(&path));
        assert!(path.exists());

        // 別の候補を新しいタブへ復元しても (タブの切り替えは modal を畳む)、残った候補と理由は出たまま。
        let good = recovery_path_for(&recovery, common::recovery::DocId::new());
        let song = common::model::Song::default();
        std::fs::write(&good, common::project::serialize_project(song, None).unwrap()).unwrap();
        app.ui_ephemeral.recovery_candidates.push(good.clone());
        app.edit_song(|song| song.bpm = 133.0);
        app.handle_event(AppEvent::RecoveryRestore(good));
        assert_eq!(app.tabs.len(), 2);
        assert!(app.ui_ephemeral.show_recovery_modal && app.ui_ephemeral.recovery_failures.contains_key(&path));

        // 消せなければ (ここではフォルダが塞いでいる)、破棄したことにしない。
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        app.handle_event(AppEvent::RecoveryDiscard(path.clone()));
        assert_eq!(app.ui_ephemeral.recovery_candidates, vec![path.clone()]);
        assert!(app.ui_ephemeral.recovery_failures[&path].starts_with("破棄できません"));
    }

    /// 持ち越しを書けなかった (置き場を作れない) タブは、黙って終了せずに確認モーダルで聞く。
    #[test]
    fn a_project_that_cannot_be_held_over_is_asked_about() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("appdata");
        std::fs::create_dir_all(&data).unwrap();
        // recovery フォルダの名前をファイルが塞いでいる。
        std::fs::write(data.join("recovery"), b"x").unwrap();
        let mut app = headless_app_with_data_root(&data);
        assert!(app.ui_prefs.app_dirs.as_ref().unwrap().recovery_dir().is_file());
        app.edit_song(|song| song.bpm = 133.0);

        app.handle_event(AppEvent::Quit(QuitRequest::USER));
        assert!(!app.shutdown.is_shutting_down());
        assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));
        assert!(app.ui_ephemeral.status_message.contains("持ち越せません"), "{}", app.ui_ephemeral.status_message);

        app.handle_event(AppEvent::DirtyGuardDiscard);
        assert!(app.shutdown.is_shutting_down(), "答えたら終了へ進む");
    }
}
