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
                // 貼った数に、貼った結果 (伸びたクリップなど) の知らせを続ける。
                let before = std::mem::take(&mut self.ui_ephemeral.status_message);
                let n = self.paste_notes_at(notes, at);
                let landed = std::mem::replace(&mut self.ui_ephemeral.status_message, before);
                self.report_paste(n, "ノート", origin, None);
                match (n, landed.is_empty()) {
                    (_, true) => {}
                    (0, false) => self.ui_ephemeral.status_message = landed,
                    (_, false) => self.ui_ephemeral.status_message += &format!("・{landed}"),
                }
            }
            PasteContent::AudioEvents { events, source_project_id, media, at } => {
                let n = self.paste_events_at(events, source_project_id, &media, at);
                self.report_paste(n, "イベント", origin, None);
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
                let n = self.paste_devices(devices, source_project_id, dest_track);
                self.report_paste(n, "プラグイン", origin, None);
            }
            PasteContent::Clips { clips, automation, source_project_id, media, dest, at } => {
                self.paste_clips_to(clips, automation, source_project_id, &media, dest, at, origin);
            }
            PasteContent::LauncherCells { cells, source_project_id, media, dest } => {
                self.paste_cells_to(cells, source_project_id, &media, dest, origin);
            }
            PasteContent::Tracks { payload, source_project_id, media, above } => {
                let n = self.paste_tracks_at(payload, source_project_id, above, &media);
                let from_tab = format!("別のタブからトラックを {n} 本コピーしました");
                self.report_paste(n, "トラック", origin, Some(from_tab));
            }
        }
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
        let n = self.paste_clips_at(clips, source_project_id, anchor, at, media);
        if let Some(automation) = automation {
            let same_project = source_project_id == self.cur.song_doc.song().project_id;
            let followed = if same_project { self.paste_following_automation(&automation, anchor, at) } else { 0 };
            if n == 0 || followed == 0 {
                let (count, noun) = match (n, followed) {
                    (0, _) => (followed, "オートメーションクリップ"),
                    _ => (n, "クリップ (付いていたオートメーションは、元のトラックにだけ貼れます)"),
                };
                return self.report_paste(count, noun, origin, None);
            }
        }
        let from_tab = match dest {
            ClipPasteDest::Track(_) => format!("別のタブからクリップを {n} 個コピーしました"),
            ClipPasteDest::NewTracks(_) => format!("別のタブからクリップを {n} 個、新しいトラックにコピーしました"),
        };
        self.report_paste(n, "クリップ", origin, Some(from_tab));
    }

    /// ランチャーのセルを貼る。行の無い余白 ([`CellPasteDest::NewTrack`]) なら末尾にトラックを
    /// 1 本足してその行に置く (同じ undo step)。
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
            CellPasteDest::NewTrack { scene_index } => self
                .append_empty_track()
                .map(|track_id| LauncherFocus { row: LauncherRow::Track(track_id), scene_index }),
        };
        let Some(focus) = focus else {
            return;
        };
        let n = self.paste_launcher_cells(cells, source_project_id, focus, media);
        self.report_paste(n, "セル", origin, Some(format!("別のタブからセルを {n} 個コピーしました")));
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
