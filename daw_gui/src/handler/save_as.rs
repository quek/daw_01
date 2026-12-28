//! handler::save_as — 名前を付けて保存: 保存先を選ぶ画面を開き、答えのタブを保存する。
//!
//! 答えが届かなくなったときの開き直しは [`crate::state::file_dialog`]。

use std::path::{Path, PathBuf};

use crate::app::{AppEvent, DirtyGuardAction};
use crate::state::AppData;
use common::protocol::ProjectKey;

impl AppData {
    /// Bitwig / Ableton / Logic 流: project = bundle directory。 UX として
    /// ユーザーは普通の「名前を付けて保存」 dialog でプロジェクト名
    /// (例: `wav03.daw`) を入力する。 daw_01 はその親フォルダ内に
    /// **同名のフォルダを作成** し、 中に project file (`wav03.daw`) と
    /// `samples/` (imported audio copy)、 将来 `bounce/` 等を配置する。
    /// = ユーザー入力 `<parent>/wav03.daw` → 実際の保存先は
    /// `<parent>/wav03/wav03.daw`。 これにより
    /// 「ファイル名だけ選んだら samples/ がどこに作られるか分からない」
    /// 旧挙動と「pick_folder dialog では新規フォルダを作れない」 問題を同時に解消する。 仕様書:
    /// `docs/plan_audio_clip.md` §5 / §13 Q2。
    pub(crate) fn action_save_as(&mut self) {
        let replaces_guarded = self.guard_waits_for_save_as();
        let ui = &mut self.ui_ephemeral;
        let Some(request) = ui.save_as_dialog.press(self.cur.key, &mut ui.status_message) else {
            return;
        };
        if replaces_guarded {
            // 「保存して閉じる」の画面を、ただの保存で開き直した: 保存だけして閉じない。
            self.ui_ephemeral.guard_after_save = None;
        }
        let dialog = rfd::FileDialog::new()
            .add_filter("daw", &["daw"])
            .set_title("プロジェクト名 / 保存先を選択 (フォルダは自動作成されます)");
        // 別スレッドで開く (`spawn_file_dialog` と同じ理由)。選んだ名前から `.daw` の path を導いて返す。
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            let path = dialog.save_file().and_then(|picked| project_file_of(&picked));
            proxy.send(AppEvent::SaveAsResolved { request, path, overwrite_asked: false });
        });
    }

    /// 保存先の答えが届いた (`None` = 取り消し / 上書きしない)。既にあるファイルなら、上書きを確かめてからもう一度
    /// ここへ来る (`overwrite_asked`)。
    pub(crate) fn on_save_as_resolved(&mut self, request: u64, path: Option<PathBuf>, overwrite_asked: bool) {
        let Some(&project) = self.ui_ephemeral.save_as_dialog.owner_of(request) else {
            if let Some(path) = path {
                self.ui_ephemeral.status_message =
                    format!("前に開いた画面で選んだ保存先なので、保存していません: {}", path.display());
            }
            return;
        };
        self.with_project(project, |app| {
            if let Some(path) = &path
                && !overwrite_asked
                && path.exists()
                && app.other_tab_with_path(path).is_none()
            {
                return app.ask_overwrite(request, path.clone());
            }
            app.ui_ephemeral.save_as_dialog.answer(request);
            match path {
                Some(path) => app.save_as_to(path),
                // 「保存して続行」 の保留操作も取りやめて、 アプリに留まる。
                None => app.drop_guard_of_cur(),
            }
        });
    }

    /// 上書きしてよいかを別スレッドで聞く。答えは [`Self::on_save_as_resolved`] へ (それまで保存先の答え待ちのまま)。
    fn ask_overwrite(&self, request: u64, path: PathBuf) {
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            let answer = rfd::MessageDialog::new()
                .set_title("プロジェクトの上書き確認")
                .set_description(format!("{} は既に存在します。 上書きしますか？", path.display()))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            let path = (answer == rfd::MessageDialogResult::Yes).then_some(path);
            proxy.send(AppEvent::SaveAsResolved { request, path, overwrite_asked: true });
        });
    }

    /// 決まった保存先へこのタブを保存する。
    pub(crate) fn save_as_to(&mut self, path: PathBuf) {
        // Open と同じ規則: 同じファイルを 2 つのタブで持たない (互いに上書きし合い、片方だけが使う素材を捨てる)。
        if self.other_tab_with_path(&path).is_some() {
            self.ui_ephemeral.status_message =
                format!("別のタブで開いているファイルなので、保存していません: {}", path.display());
            self.drop_guard_of_cur();
            return;
        }
        if let Some(dir) = path.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            self.ui_ephemeral.status_message =
                format!("プロジェクトフォルダの作成に失敗: {} ({e})", dir.display());
            // 保存できないなら操作を実行しない (データ損失回避)。
            self.drop_guard_of_cur();
            return;
        }
        // 「保存して続行」 の続きは、保存が済んだところ (`finish_save`) が実行する。
        self.begin_save(path);
    }

    /// このタブの保存先の答えを待つのをやめる (閉じた / 別の曲を開いたので、答えの行き先がもう無い)。
    pub(crate) fn forget_save_as_of(&mut self, project: ProjectKey) {
        self.ui_ephemeral.save_as_dialog.abandon(&project);
        self.ui_ephemeral.guard_after_save.take_if(|g| g.project == project);
    }

    /// 「保存して閉じる」の保存先を待っている間に、また `keys` を閉じようとした。`true` = 前の分は閉じるのを
    /// やめたので (選択はまだ待つ。答えれば保存だけする)、`keys` を閉じる流れを最初から始めてよい。
    pub(crate) fn press_close_while_saving(&mut self, keys: &[ProjectKey]) -> bool {
        let ui = &mut self.ui_ephemeral;
        let Some(guard) = ui.guard_after_save.take_if(|g| ui.save_as_dialog.waiting_for(&g.project)) else {
            return false;
        };
        if ui.save_as_dialog.tell_still_open(&mut ui.status_message) {
            ui.guard_after_save = Some(guard);
            return false;
        }
        if !matches!(&guard.action, DirtyGuardAction::CloseTabs(waiting) if waiting == keys) {
            return true;
        }
        // 同じものを閉じる: もう聞かずに、保存先の画面だけを開き直す。
        self.switch_tab(guard.project);
        self.action_save_as();
        self.ui_ephemeral.guard_after_save = Some(guard);
        false
    }
}

/// 選んだ名前 `<親>/<名前>` から、保存する `<親>/<名前>/<名前>.daw` を導く。既にあるプロジェクトのファイルそのものを
/// 選んだなら、そのファイル。
fn project_file_of(picked: &Path) -> Option<PathBuf> {
    let stem = picked.file_stem()?.to_str()?;
    let parent = picked.parent().unwrap_or_else(|| Path::new("."));
    let file = format!("{stem}.daw");
    if picked.is_file() && picked.ends_with(Path::new(stem).join(&file)) {
        return Some(picked.to_path_buf());
    }
    Some(parent.join(stem).join(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picking_a_project_file_itself_means_that_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x").join("x.daw");
        assert_eq!(project_file_of(&dir.path().join("x")), Some(file.clone()));
        assert_eq!(project_file_of(&dir.path().join("x.daw")), Some(file.clone()));
        std::fs::create_dir(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"").unwrap();
        assert_eq!(project_file_of(&file), Some(file));
    }
}
