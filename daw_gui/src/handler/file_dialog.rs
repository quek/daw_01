//! handler::file_dialog — OS のファイル選択を開き、答えを、開いたときのタブと曲に使う。
//!
//! 選択の画面は本体を塞がないので、待つ間にタブを切り替え・閉じ、別の曲を開ける。答えを使うか
//! どうかは、ここだけで決める (ファイルの種類ごとには決めない)。Save As は上書きの確認と「保存して閉じる」があるので
//! `handler::save_as` が持つ。

use std::path::{Path, PathBuf};

use crate::app_types::*;
use crate::event::AppEvent;
use crate::state::{AppData, PendingRender};
use crate::state::file_dialog::DialogOwner;

impl AppData {
    /// いま選択を開いたら、その答えを使う相手 (今のタブの、今の曲)。
    #[must_use]
    pub fn dialog_owner(&self) -> DialogOwner {
        DialogOwner { project: self.cur.key, document: self.cur.song_doc.id_session() }
    }

    /// native file dialog を **別スレッド** で開く共通処理。 dialog を
    /// GUI スレッドで同期に開くと、 dialog を閉じるまで event loop が
    /// 止まり、 描画も入力も固まる。 構築済み dialog (`rfd::FileDialog` は `Send`) を
    /// 専用スレッドへ move して開く。 答えは、開いたときのタブと曲を添えた `FileDialogResult` で
    /// GUI スレッドへ返し、 `on_file_dialog_result` が受ける。書き出しの保存先は、前に選んだフォルダから始める。
    pub(crate) fn spawn_file_dialog(
        &mut self,
        dialog: rfd::FileDialog,
        mode: FileDialogMode,
        kind: FileDialogKind,
    ) {
        let last_dir = self.ui_prefs.export.dir_mut(&kind).and_then(|dir| dir.clone());
        let owner = self.dialog_owner();
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            // 繋がらない NAS のフォルダは、在るかを見るだけで何秒も止まる。
            let dialog = match last_dir.filter(|dir| dir.is_dir()) {
                Some(dir) => dialog.set_directory(dir),
                None => dialog,
            };
            let paths: Vec<PathBuf> = match mode {
                FileDialogMode::Save => dialog.save_file().into_iter().collect(),
                FileDialogMode::PickFile => dialog.pick_file().into_iter().collect(),
                FileDialogMode::PickFolders => dialog.pick_folders().unwrap_or_default(),
                FileDialogMode::PickFiles => dialog.pick_files().unwrap_or_default(),
            };
            proxy.send(AppEvent::FileDialogResult { owner, kind, paths });
        });
    }

    /// ファイル選択の答えが届いた。曲に使う答え (`FileDialogKind::is_for_song`) なら、開いたタブを訪問して呼ばれる
    /// (`AppEvent::target_project`。閉じたタブなら、見えているタブのまま)。`paths` 空 = キャンセル。
    pub(crate) fn on_file_dialog_result(&mut self, owner: DialogOwner, kind: FileDialogKind, paths: Vec<PathBuf>) {
        if !self.close_export_dialog_slot(&kind, &paths) || paths.is_empty() {
            return;
        }
        let for_song = kind.is_for_song();
        let refusal = if for_song && owner.project != self.cur.key {
            Some("選んでいる間にタブを閉じたので")
        } else if for_song && owner.document != self.cur.song_doc.id_session() {
            Some("選んでいる間にそのタブの曲が入れ替わったので")
        } else if matches!(kind, FileDialogKind::AddBrowserPlaces) {
            // タブも曲も替えない。
            None
        } else if !for_song || self.tabs.visiting_from.is_some() {
            self.front_tab_must_stay()
        } else {
            None
        };
        if let Some(reason) = refusal {
            let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            self.ui_ephemeral.status_message = format!("{reason}、選んだファイルは使っていません: {}", names.join(", "));
            return;
        }
        // 裏のタブに使うなら、そのタブを出す (結果と、書き出しの進み具合・取り消しが見えるように)。
        self.activate_visited_tab();
        self.use_file_dialog_answer(kind, paths);
    }

    /// 見えているタブを、いま別のタブに替えられない理由。保存の確認も、画面を塞ぐ書き出し / 解析も、見えているタブの
    /// ものとして出ている (替えると、別の曲を保存・破棄したり、画面の書き出しが中止になったりする)。
    fn front_tab_must_stay(&self) -> Option<&'static str> {
        let front = self.tabs.visiting_from.and_then(|key| self.tab(key)).unwrap_or(&self.cur);
        if self.ui_ephemeral.dirty_guard.is_some() {
            Some("保存するかを確認している途中なので")
        } else if front.export_or_analysis_busy() || front.transport.pending_render.as_ref().is_some_and(PendingRender::blocks_screen) {
            Some("書き出しか解析の途中なので")
        } else {
            None
        }
    }

    /// 動画の書き出し先なら、その返事待ちを終える。`false` = 開き直す前の画面の答えなので使わない。
    fn close_export_dialog_slot(&mut self, kind: &FileDialogKind, paths: &[PathBuf]) -> bool {
        let FileDialogKind::ExportMp4 { request, .. } = kind else {
            return true;
        };
        let current = self.ui_ephemeral.export_dialog.answer(*request).is_some();
        match paths.first() {
            Some(path) if !current => {
                self.ui_ephemeral.status_message =
                    format!("前に開いた画面で選んだ保存先なので、書き出していません: {}", path.display());
            }
            None if current => self.ui_ephemeral.status_message = "動画の書き出しをキャンセルしました".into(),
            _ => {}
        }
        current
    }

    /// 選ばれた `paths` を、今のタブに使う。取り込みはどれも位置の情報が無いので `NoHint` (置き場は取り込みが決める)。
    fn use_file_dialog_answer(&mut self, kind: FileDialogKind, paths: Vec<PathBuf>) {
        let Some(path) = paths.first().cloned() else {
            return;
        };
        if let Some(last) = self.ui_prefs.export.dir_mut(&kind)
            && last.as_deref() != path.parent()
        {
            *last = path.parent().map(Path::to_path_buf);
            self.persist_app_config();
        }
        match kind {
            FileDialogKind::OpenProject => self.open_path_in_tab(path),
            FileDialogKind::ExportMp4 { range_beats, opts, .. } => self.action_begin_export_mp4(path, range_beats, opts),
            FileDialogKind::ExportWav { range } => self.export_wav_to(path, range),
            FileDialogKind::ExportMidi => self.export_midi_to(&path),
            FileDialogKind::ImportAudio => self.action_import_audio(paths, ImportTrackTarget::NoHint, None),
            FileDialogKind::ImportVideo => self.action_import_video(paths, ImportTrackTarget::NoHint, None),
            FileDialogKind::ImportImage => self.action_import_image(paths, ImportTrackTarget::NoHint, None),
            FileDialogKind::ImportMidi => self.action_import_midi(paths, ImportTrackTarget::NoHint, None),
            FileDialogKind::AddAudioEvent { clip, position_in_clip_beats } => {
                self.handle_event(AppEvent::AddAudioEventFromFile { clip, path, position_in_clip_beats });
            }
            FileDialogKind::SaveChordPreset { ids } => self.save_chord_preset(&path, &ids),
            FileDialogKind::AddBrowserPlaces => self.add_browser_places(paths),
            FileDialogKind::InsertChordPreset { at } => self.insert_chord_preset(&path, at),
        }
    }
}
