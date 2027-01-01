//! handler::clipboard_event — 貼り付け / カット / コピーの入口 (`AppEvent::Clipboard`)。
//!
//! 貼り先の解決 (ポインタ下の面 / タブ間ドラッグの着地行) は view が済ませて
//! [`PasteContent`] に載せる。ここは適用とステータスの文言だけを持つ — 1 event の中で
//! 走るので、トラックを足してから貼る操作も 1 undo step になる。

use crate::event_clipboard::{CellPasteDest, ClipPasteDest, ClipboardEvent, PasteContent, PasteOrigin};
use crate::event_launcher::LauncherRow;
use crate::state::{AppData, LauncherFocus};

impl AppData {
    /// [`ClipboardEvent`] の処理 (`AppEvent::Clipboard` の 1 arm)。
    pub(crate) fn handle_clipboard_event(&mut self, ev: ClipboardEvent) {
        match ev {
            ClipboardEvent::Paste { content, origin } => self.paste_content(content, origin),
            ClipboardEvent::CopyTracks(ids) => self.copy_tracks(ids),
            ClipboardEvent::CutTracks(ids) => self.cut_tracks(ids),
            ClipboardEvent::CopyDevices(ids) => self.copy_devices(ids),
            ClipboardEvent::CutDevices(ids) => self.cut_devices(ids),
            ClipboardEvent::CutTimeSelection => self.remove_time_selection(true),
        }
    }

    fn paste_content(&mut self, content: PasteContent, origin: PasteOrigin) {
        match content {
            PasteContent::Notes { notes, at } => {
                self.paste_and_report("ノート", origin, None, |app| app.paste_notes_at(notes, at));
            }
            PasteContent::AudioEvents { copy, source_project_id, media, at } => {
                self.paste_and_report("イベント", origin, None, |app| app.paste_events_at(copy, source_project_id, &media, at));
            }
            PasteContent::AutomationPoints { points, lane, at } => {
                let n = self.paste_points_at(points, lane, at);
                self.report_paste(n, "オートメーションポイント", origin, None);
            }
            PasteContent::AutomationPointsIntoClip { points, clip, at } => {
                let n = self.paste_points_into_clip(points, clip, at);
                self.report_paste(n, "オートメーションポイント", origin, None);
            }
            PasteContent::AutomationClips { clips, source_project_id, lane, at } => {
                let copied = clips.len();
                let n = self.paste_automation_clips_at(clips, source_project_id, lane, at);
                self.report_paste(n, "オートメーションクリップ", origin, None);
                if self.lane_scale_or_say(lane).is_some() && n < copied {
                    let left = copied - n;
                    self.ui_ephemeral.status_message =
                        format!("貼り付け: {n} オートメーションクリップ ({left} 個は、下に貼れるレーンがありませんでした)");
                }
            }
            PasteContent::Devices { devices, source_project_id, dest_track } => {
                self.paste_and_report("プラグイン", origin, None, |app| app.paste_devices(devices, source_project_id, dest_track));
            }
            PasteContent::Clips { clips, automation, source_project_id, media, dest, at } => {
                self.paste_clips_to(clips, automation, source_project_id, &media, dest, at, origin);
            }
            PasteContent::LauncherCells { cells, source_project_id, media, dest } => {
                self.paste_cells_to(cells, source_project_id, &media, dest, origin);
            }
            PasteContent::Tracks { payload, source_project_id, media, above } => {
                let from_tab = |n| format!("別のタブからトラックを {n} 本コピーしました");
                self.paste_and_report("トラック", origin, Some(from_tab), |app| app.paste_tracks_at(payload, source_project_id, above, &media));
            }
        }
    }

    /// トラック `hovered` の行に貼るとき、写しの一番上の行が入るトラック。グループの行なら、そのグループから写した物
    /// (`top_track` = 写したときの一番上の行) は、元の子のトラックへ戻る: グループの行に見えているのは子のクリップなので。
    pub(crate) fn clip_paste_track(&self, hovered: u32, top_track: Option<u32>, source_project_id: u64) -> u32 {
        let song = self.cur.song_doc.song();
        let from_here = |top: &u32| {
            source_project_id == song.project_id && song.track_is_pure_group(hovered) && song.track_is_within(*top, hovered)
        };
        top_track.filter(from_here).unwrap_or(hovered)
    }

    /// クリップと、付いてきたオートメーションを貼る。行の無い余白 ([`ClipPasteDest::NewTracks`]) なら、要る本数の
    /// トラックを足してから貼る (同じ undo step)。
    #[allow(clippy::too_many_arguments)]
    fn paste_clips_to(
        &mut self,
        clips: Vec<crate::clipboard::ClipCopy>,
        automation: Option<crate::clipboard::FollowingAutomation>,
        source_project_id: u64,
        media: &common::model::MediaManifest,
        dest: ClipPasteDest,
        at: f64,
        origin: PasteOrigin,
    ) {
        let anchor = match dest {
            ClipPasteDest::Track(id) => Some(id),
            ClipPasteDest::NewTracks(n) => self.append_empty_tracks(n),
        };
        // トラックを足せなかった (書き出し中) なら何も貼らない。
        let Some(anchor) = anchor else {
            return;
        };
        let (n, notice) = self.paste_with_notice(|app| app.paste_clips_at(clips, source_project_id, anchor, at, media));
        if let Some(automation) = automation {
            let same_project = source_project_id == self.cur.song_doc.song().project_id;
            let followed = if same_project { self.paste_following_automation(&automation, anchor, at) } else { 0 };
            if n == 0 || followed == 0 {
                let (count, noun) = match (n, followed) {
                    (0, _) => (followed, "オートメーションクリップ"),
                    _ => (n, "クリップ (付いていたオートメーションは、元のトラックにだけ貼れます)"),
                };
                self.report_paste(count, noun, origin, None);
                return self.follow_with_notice(count, &notice);
            }
        }
        let from_tab = match dest {
            ClipPasteDest::Track(_) => format!("別のタブからクリップを {n} 個コピーしました"),
            ClipPasteDest::NewTracks(_) => format!("別のタブからクリップを {n} 個、新しいトラックにコピーしました"),
        };
        self.report_paste(n, "クリップ", origin, Some(from_tab));
        self.follow_with_notice(n, &notice);
    }

    /// ランチャーのセルを貼る。行の無い余白 ([`CellPasteDest::NewTracks`]) なら末尾にトラックを足して置く (同じ undo step)。
    fn paste_cells_to(
        &mut self,
        cells: Vec<crate::clipboard::LauncherCellCopy>,
        source_project_id: u64,
        media: &common::model::MediaManifest,
        dest: CellPasteDest,
        origin: PasteOrigin,
    ) {
        let focus = match dest {
            CellPasteDest::Cell(focus) => Some(focus),
            CellPasteDest::NewTracks { count, scene_index } => self
                .append_empty_tracks(count)
                .map(|track_id| LauncherFocus { row: LauncherRow::Track(track_id), scene_index }),
        };
        let Some(focus) = focus else {
            return;
        };
        let from_tab = |n| format!("別のタブからセルを {n} 個コピーしました");
        self.paste_and_report("セル", origin, Some(from_tab), |app| app.paste_launcher_cells(cells, source_project_id, focus, media));
    }

    /// `paste` (貼った数を返す) を行い、貼った数に、貼った結果の知らせを続けて出す。
    fn paste_and_report(
        &mut self,
        noun: &str,
        origin: PasteOrigin,
        from_tab: Option<fn(usize) -> String>,
        paste: impl FnOnce(&mut Self) -> usize,
    ) {
        let (n, notice) = self.paste_with_notice(paste);
        self.report_paste(n, noun, origin, from_tab.map(|message| message(n)));
        self.follow_with_notice(n, &notice);
    }

    /// `paste` を行い、貼った数と、その間に出た知らせ (伸びたクリップ・外した配線・複製できない素材など) を返す。
    fn paste_with_notice(&mut self, paste: impl FnOnce(&mut Self) -> usize) -> (usize, String) {
        let before = std::mem::take(&mut self.ui_ephemeral.status_message);
        let n = paste(self);
        (n, std::mem::replace(&mut self.ui_ephemeral.status_message, before))
    }

    /// 知らせ `notice` を、貼った数 `n` の文言の後に続ける (1 つも貼れなければ、その理由だけを出す)。
    fn follow_with_notice(&mut self, n: usize, notice: &str) {
        match (n, notice.is_empty()) {
            (_, true) => {}
            (0, false) => self.ui_ephemeral.status_message = notice.to_string(),
            (_, false) => self.ui_ephemeral.status_message += &format!("・{notice}"),
        }
    }

    /// 貼り付けの結果をステータスバーへ。`Ctrl+V` は **0 件なら出さない** (「貼れなかった」のに
    /// 成功の文言が出ると何が起きたか分からない)、タブ間のドラッグは `from_tab` の文言を出す。
    fn report_paste(&mut self, count: usize, noun: &str, origin: PasteOrigin, from_tab: Option<String>) {
        match (origin, from_tab) {
            (PasteOrigin::Clipboard, _) if count > 0 => {
                self.ui_ephemeral.status_message = format!("貼り付け: {count} {noun}");
            }
            (PasteOrigin::OtherTab, Some(message)) => self.ui_ephemeral.status_message = message,
            _ => {}
        }
    }
}
