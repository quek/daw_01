//! handler::track_preset — トラックプリセットの保存 / 追加 / 改名 / 削除 (`docs/plan_track_preset.md`)。
//! ファイルは [`crate::track_preset_store`]、曲へ足すのはトラックの貼り付け
//! ([`AppData::paste_tracks_at`]) と同じ経路。

use std::path::{Path, PathBuf};

use common::model::Song;
use common::recovery::DocId;

use crate::app::PendingStateRequest;
use crate::clipboard::ClipboardPayload;
use crate::event_track_preset::TrackPresetEvent;
use crate::state::AppData;
use crate::state::track_preset::{BrowseDialog, RowAction, SaveDialog, SaveTrackPreset, TrackPresetDialog};
use crate::track_preset_store as store;

impl AppData {
    pub(crate) fn handle_track_preset_event(&mut self, ev: TrackPresetEvent) {
        match ev {
            TrackPresetEvent::Save { track_ids } => self.open_save_track_preset(&track_ids),
            TrackPresetEvent::ConfirmSave => self.confirm_save_track_preset(),
            TrackPresetEvent::Browse { above } => {
                let Some(root) = self.track_presets_root() else { return };
                let dialog = BrowseDialog { presets: store::list(&root), above, reveal: true, ..BrowseDialog::default() };
                self.ui_ephemeral.track_preset_dialog = Some(TrackPresetDialog::Browse(dialog));
            }
            TrackPresetEvent::Insert(id) => self.insert_track_preset(id),
            TrackPresetEvent::CommitRename => self.commit_track_preset_rename(),
            TrackPresetEvent::Delete(id) => self.change_track_preset_files(|root| store::delete(root, id)),
            TrackPresetEvent::Close => self.close_track_preset_dialog(),
            TrackPresetEvent::SetName(name) => {
                if let Some(TrackPresetDialog::Save(d)) = &mut self.ui_ephemeral.track_preset_dialog {
                    d.name = name;
                    d.confirm_overwrite = false;
                }
            }
            TrackPresetEvent::SetQuery(query) => self.browse_presets(|d| {
                d.query = query;
                d.cursor = 0;
                d.reveal = true;
                d.row_action = None;
            }),
            TrackPresetEvent::MoveCursor(by) => self.browse_presets(|d| {
                let last = d.visible().len().saturating_sub(1);
                d.cursor = d.cursor.saturating_add_signed(by as isize).min(last);
                d.reveal = true;
            }),
            TrackPresetEvent::BeginRename(id) => self.browse_presets(|d| {
                if let Some(p) = d.presets.iter().find(|p| p.id == id) {
                    d.row_action = Some(RowAction::Rename { id, name: p.name.clone() });
                }
            }),
            TrackPresetEvent::SetRename(new) => self.browse_presets(|d| {
                if let Some(RowAction::Rename { name, .. }) = &mut d.row_action {
                    *name = new;
                }
            }),
            TrackPresetEvent::AskDelete(id) => self.browse_presets(|d| d.row_action = Some(RowAction::ConfirmDelete(id))),
            TrackPresetEvent::CancelRowAction => self.browse_presets(|d| d.row_action = None),
        }
    }

    /// 一覧が開いていれば、その状態を変える。
    fn browse_presets(&mut self, f: impl FnOnce(&mut BrowseDialog)) {
        if let Some(TrackPresetDialog::Browse(d)) = &mut self.ui_ephemeral.track_preset_dialog {
            f(d);
        }
    }

    /// プリセットの置き場。per-user データフォルダが無ければ status に出して `None`。
    fn track_presets_root(&mut self) -> Option<PathBuf> {
        let root = self.ui_prefs.app_dirs.as_ref().map(common::app_dirs::AppDirs::track_presets_dir);
        if root.is_none() {
            self.ui_ephemeral.status_message = "プリセットの置き場 (per-user データフォルダ) がありません".into();
        }
        root
    }

    fn open_save_track_preset(&mut self, track_ids: &[u32]) {
        let track_ids = self.subtree_ids_in_song_order(track_ids);
        // 名前の初期値は、選んだ中で一番上のトラックの名前。
        let Some(name) = track_ids.first().map(|&id| self.cur.song_doc.song().track_display_name(id).into_owned()) else {
            self.ui_ephemeral.status_message = "保存するトラックを選んでください".into();
            return;
        };
        let Some(root) = self.track_presets_root() else { return };
        let dialog = SaveDialog { track_ids, name, presets: store::list(&root), confirm_overwrite: false };
        self.ui_ephemeral.track_preset_dialog = Some(TrackPresetDialog::Save(dialog));
    }

    fn confirm_save_track_preset(&mut self) {
        let Some(TrackPresetDialog::Save(d)) = &mut self.ui_ephemeral.track_preset_dialog else { return };
        let name = d.name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let replace = d.same_name().map(|p| p.id);
        if replace.is_some() && !d.confirm_overwrite {
            d.confirm_overwrite = true;
            return;
        }
        let req = SaveTrackPreset { track_ids: std::mem::take(&mut d.track_ids), name, replace };
        self.ui_ephemeral.track_preset_dialog = None;
        // plugin があれば今のつまみの値を取ってから書く (コピーと同じ)。
        if self.tracks_have_plugin(&req.track_ids) {
            self.ui_ephemeral.status_message = "トラックプリセットを保存中...".into();
            self.enqueue_state_request(PendingStateRequest::SaveTrackPreset(req));
        } else {
            self.write_track_preset(&req);
        }
    }

    /// 保存の本体。Song の plugin state は最新化済み前提。
    pub(crate) fn write_track_preset(&mut self, req: &SaveTrackPreset) {
        let Some(root) = self.track_presets_root() else { return };
        let mut song = tracks_only(self.cur.song_doc.song(), &req.track_ids);
        crate::app_types::stamp_plugin_names(&self.ipc.plugin_db, &mut song);
        let count = song.tracks.len();
        if count == 0 {
            self.ui_ephemeral.status_message = "保存するトラックがもうありません".into();
            return;
        }
        let saved = store::save(&root, &req.name, song, self.project_dir().as_deref(), req.replace);
        self.ui_ephemeral.status_message = match saved {
            Ok(()) => format!("トラックプリセット「{}」を保存しました ({count} トラック)", req.name),
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "failed to save track preset");
                format!("トラックプリセットを保存できません: {e:#}")
            }
        };
        self.reload_browser_track_presets();
    }

    fn insert_track_preset(&mut self, id: DocId) {
        let Some(TrackPresetDialog::Browse(d)) = &self.ui_ephemeral.track_preset_dialog else { return };
        let above = d.above;
        if self.track_presets_root().is_none() {
            return;
        }
        self.ui_ephemeral.track_preset_dialog = None;
        self.insert_track_preset_above(id, above);
    }

    /// プリセットを `above` のトラックの上に足す (`None` = 選んでいるトラックの上、居ない id = 一番下)。
    pub(crate) fn insert_track_preset_above(&mut self, id: DocId, above: Option<u32>) {
        let Some(root) = self.track_presets_root() else { return };
        let (common::project::LoadedProject { song, lyrics_changed, .. }, dir) = match store::load(&root, id) {
            Ok(loaded) => loaded,
            Err(e) => {
                self.ui_ephemeral.status_message = format!("トラックプリセットを読めません: {e:#}");
                return;
            }
        };
        let ids: Vec<u32> = song.tracks.iter().map(|t| t.id).collect();
        let payload = ClipboardPayload::Tracks(Self::track_copies_of(&song, &ids));
        let mut media = payload.media_manifest(&song, Some(&dir));
        // 素材をこの曲の置き場へ写す。1 つでも写せなければ足さない (理由は写す側が status に出した) —
        // プリセットの中を指したまま足すと、プリセットを消したときに曲の素材が消える。
        if !self.adopt_foreign_media(&mut media) {
            return;
        }
        let ClipboardPayload::Tracks(copies) = payload else { return };
        let above = above.or_else(|| self.cursor_track_id()).unwrap_or(0);
        // 写し元の id 空間は別物 (0 = どの曲とも一致しない)。
        let n = self.paste_tracks_at(copies, 0, above, &media);
        if n > 0 {
            self.ui_ephemeral.status_message = format!("トラックプリセットを追加しました ({n} トラック)");
            self.append_status(&super::project::lyrics_changed_note(lyrics_changed).unwrap_or_default());
        }
    }

    fn commit_track_preset_rename(&mut self) {
        let Some(TrackPresetDialog::Browse(d)) = &self.ui_ephemeral.track_preset_dialog else { return };
        let Some(RowAction::Rename { id, name }) = &d.row_action else { return };
        let (id, name) = (*id, name.trim().to_string());
        if name.is_empty() {
            return;
        }
        if d.presets.iter().any(|p| p.id != id && p.name == name) {
            self.ui_ephemeral.status_message = format!("「{name}」という名前のプリセットは既にあります");
            return;
        }
        self.change_track_preset_files(|root| store::rename(root, id, &name));
    }

    /// 置き場のファイルを変えて一覧を読み直す。
    fn change_track_preset_files(&mut self, f: impl FnOnce(&Path) -> anyhow::Result<()>) {
        let Some(root) = self.track_presets_root() else { return };
        if let Err(e) = f(&root) {
            self.ui_ephemeral.status_message = format!("トラックプリセットを変更できません: {e:#}");
        }
        self.browse_presets(|d| {
            d.presets = store::list(&root);
            d.row_action = None;
            d.cursor = d.cursor.min(d.visible().len().saturating_sub(1));
        });
        self.reload_browser_track_presets();
    }

    /// Esc / 外クリック。行の改名や確認の途中なら、それだけをやめて一覧に戻る。
    fn close_track_preset_dialog(&mut self) {
        if let Some(TrackPresetDialog::Browse(d)) = &mut self.ui_ephemeral.track_preset_dialog
            && d.row_action.take().is_some()
        {
            return;
        }
        self.ui_ephemeral.track_preset_dialog = None;
    }
}

/// `song` から `track_ids` のトラックと、それが使うもの (中身 / 素材 / モジュレーター / シーンの並び) だけの Song。
/// 曲全体の設定 (master の FX・セクション・コードなど) は持たない。使わない中身は保存時の正規化が落とす。
fn tracks_only(song: &Song, track_ids: &[u32]) -> Song {
    Song {
        bpm: song.bpm,
        time_sig: song.time_sig,
        length_beats: song.length_beats,
        project_id: song.project_id,
        ids: song.ids.clone(),
        tracks: song.tracks.iter().filter(|t| track_ids.contains(&t.id)).cloned().collect(),
        clip_contents: song.clip_contents.clone(),
        clip_content_names: song.clip_content_names.clone(),
        media: song.media.clone(),
        mod_sources: song.mod_sources.iter().filter(|m| track_ids.contains(&m.owner_track_id)).cloned().collect(),
        scenes: song.scenes.clone(),
        video_resolution: song.video_resolution,
        video_framerate: song.video_framerate,
        ..Song::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::app_dirs::AppDirs;
    use common::model::{
        AutomationTarget, Clip, ClipContent, ImageContent, ImageEvent, ImageSource, ImageSourcePath, ModRouting, ModSource, MouthMap, Polarity,
        TextContent, Track, TrackBuiltinParam,
    };

    use crate::app::AppEvent;
    use crate::test_support::headless_app_with_data_root;

    const VOCAL: u32 = 10;
    const GROUP: u32 = 11;
    const MOUTH: u32 = 12;

    fn send(app: &mut AppData, ev: TrackPresetEvent) {
        app.handle_event(AppEvent::TrackPreset(ev));
    }

    fn image(song: &mut Song, path: &Path, bytes: &[u8]) -> u32 {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        let id = song.alloc_image_source_id();
        let source = ImageSource {
            path: ImageSourcePath::Absolute(path.into()),
            name: path.file_name().unwrap().to_str().unwrap().into(),
            width: 10,
            height: 20,
            format: "Png".into(),
        };
        song.media.image_sources.insert(id, source);
        id
    }

    /// 歌声トラック (口パクの出力先 = 口トラック) と、立ち絵のグループ + 口トラック。口トラックには画像と歌詞の字幕の
    /// クリップ、割り当てだけで使う口の画像、音量を動かす LFO がある。同じファイル名の別の画像も混ぜる。
    fn tachie(app: &mut AppData, media: &Path) {
        app.edit_song(|song| {
            let body = image(song, &media.join("a/体.png"), b"body");
            let open = image(song, &media.join("b/体.png"), b"mouth");
            let event = ImageEvent { source_id: body, event_length_beats: 4.0, ..ImageEvent::default() };
            let picture = song.alloc_content(ClipContent::Image(ImageContent { events: vec![event] }), "絵".into());
            let lyric = TextContent { lyric_track: Some(VOCAL), ..TextContent::default() };
            let lyric = song.alloc_content(ClipContent::Text(lyric), "字幕".into());
            let clip = |id, content_id, start_beat| Clip { id, content_id, start_beat, length_beats: 4.0, ..Clip::default() };
            let source_id = song.alloc_mod_source_id();
            song.mod_sources.push(ModSource { id: source_id, owner_track_id: MOUTH, color: [1.0; 3], kind: Default::default(), enabled: true });
            let routing = ModRouting {
                id: song.alloc_mod_routing_id(),
                target: AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                source_id,
                depth: 0.5,
                polarity: Polarity::Unipolar,
                enabled: true,
            };
            song.ids.next_track_id = 20;
            song.tracks = vec![
                Track { id: VOCAL, name: "歌".into(), lipsync_target_track: Some(MOUTH), ..Track::default() },
                Track { id: GROUP, name: "立ち絵".into(), ..Track::default() },
                Track {
                    id: MOUTH,
                    name: "口".into(),
                    parent_group_id: Some(GROUP),
                    clips: vec![clip(1, picture, 8.0), clip(2, lyric, 16.0)],
                    mouth_map: Some(MouthMap { a: open, ..MouthMap::default() }),
                    mod_routings: vec![routing],
                    ..Track::default()
                },
            ];
        });
    }

    fn save_as(app: &mut AppData, track_ids: Vec<u32>, name: &str) {
        send(app, TrackPresetEvent::Save { track_ids });
        send(app, TrackPresetEvent::SetName(name.into()));
        send(app, TrackPresetEvent::ConfirmSave);
    }

    fn presets(app: &AppData) -> Vec<store::PresetEntry> {
        store::list(&app.ui_prefs.app_dirs.as_ref().unwrap().track_presets_dir())
    }

    /// 元の素材もプリセットも消えた後の別の曲に、画像・口パク・歌詞の字幕・LFO・位置が揃って残り、1 手で戻せる。
    #[test]
    fn a_saved_tachie_is_added_whole_to_another_song() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut app = headless_app_with_data_root(dirs.root());
        let media = tmp.path().join("media");
        tachie(&mut app, &media);
        save_as(&mut app, vec![VOCAL, GROUP], "ずんだもん");
        assert!(app.ui_ephemeral.status_message.contains("保存しました"), "{}", app.ui_ephemeral.status_message);
        let entry = presets(&app).remove(0);
        assert_eq!((entry.name.as_str(), entry.tracks.join(",")), ("ずんだもん", "歌,立ち絵,口".into()));
        std::fs::remove_dir_all(&media).unwrap();

        app.new_tab().unwrap();
        // 貼り先の同じ番号のモジュレーターや画像と取り違えないこと。
        app.edit_song(|song| {
            let id = song.alloc_mod_source_id();
            song.mod_sources.push(ModSource { id, owner_track_id: 1, color: [0.0; 3], kind: Default::default(), enabled: true });
        });
        let before = app.cur.song_doc.song().clone();
        send(&mut app, TrackPresetEvent::Browse { above: None });
        send(&mut app, TrackPresetEvent::Insert(entry.id));
        assert!(app.ui_ephemeral.status_message.contains("追加しました"), "{}", app.ui_ephemeral.status_message);
        assert!(app.ui_ephemeral.track_preset_dialog.is_none());
        store::delete(&dirs.track_presets_dir(), entry.id).unwrap();

        let song = app.cur.song_doc.song();
        let find = |name: &str| song.tracks.iter().find(|t| t.name == name).unwrap();
        let (vocal, group, mouth) = (find("歌"), find("立ち絵"), find("口"));
        assert_eq!(mouth.parent_group_id, Some(group.id));
        assert_eq!(vocal.lipsync_target_track, Some(mouth.id));
        assert_eq!(mouth.clips.iter().map(|c| c.start_beat).collect::<Vec<_>>(), [8.0, 16.0]);
        let bytes = |id: u32| match &song.media.image_sources[&id].path {
            ImageSourcePath::Absolute(p) => std::fs::read(p).unwrap(),
            other => panic!("{other:?}"),
        };
        let content = |i: usize| &song.clip_contents[&mouth.clips[i].content_id];
        assert_eq!(bytes(content(0).image_events().unwrap()[0].source_id), b"body");
        assert_eq!(bytes(mouth.mouth_map.as_ref().unwrap().a), b"mouth");
        assert_eq!(content(1).text().unwrap().lyric_track, Some(vocal.id));
        let source = song.mod_sources.iter().find(|m| m.id == mouth.mod_routings[0].source_id).unwrap();
        assert_eq!(source.owner_track_id, mouth.id);

        app.handle_event(AppEvent::Undo);
        let after = app.cur.song_doc.song();
        assert_eq!((after.tracks.len(), after.mod_sources.len()), (before.tracks.len(), before.mod_sources.len()));
    }

    /// 歌声トラックを含めずに保存した口トラックは、元の曲の歌から作った口パクを連れて来ない。
    #[test]
    fn a_mouth_track_without_its_singer_brings_no_lipsync() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = headless_app_with_data_root(&tmp.path().join("appdata"));
        tachie(&mut app, &tmp.path().join("media"));
        app.edit_song(|song| song.track_by_id_mut(MOUTH).unwrap().clips[0].auto_lipsync = true);
        save_as(&mut app, vec![GROUP], "A");
        let id = presets(&app)[0].id;
        app.new_tab().unwrap();
        send(&mut app, TrackPresetEvent::Browse { above: None });
        send(&mut app, TrackPresetEvent::Insert(id));
        let mouth = app.cur.song_doc.song().tracks.iter().find(|t| t.name == "口").unwrap();
        assert_eq!(mouth.clips.iter().map(|c| c.start_beat).collect::<Vec<_>>(), [16.0]);
    }

    /// 同じ曲の中で切り取って貼っても、LFO と、歌詞の字幕が指す歌声トラックが残る。複製は LFO を増やさない。
    #[test]
    fn cut_and_paste_keeps_modulation_and_the_lyric_link() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = headless_app_with_data_root(&tmp.path().join("appdata"));
        tachie(&mut app, &tmp.path().join("media"));
        app.edit_song(|song| song.tracks.push(Track { id: 19, name: "残る".into(), ..Track::default() }));
        app.duplicate_tracks_inner(&[MOUTH], true);
        assert_eq!(app.cur.song_doc.song().mod_sources.len(), 1);
        app.cut_tracks_inner(&[VOCAL, GROUP, MOUTH]);
        assert!(app.cur.song_doc.song().mod_sources.is_empty());
        let json = app.ui_ephemeral.pending_clipboard_write.take().unwrap();
        let env = crate::clipboard::ClipboardEnvelope::from_json(&json).unwrap();
        let (pid, media) = (app.paste_source(env.source()), env.media.clone());
        let ClipboardPayload::Tracks(copies) = env.payload else { panic!() };
        app.paste_tracks_at(copies, pid, 19, &media);
        let song = app.cur.song_doc.song();
        let find = |name: &str| song.tracks.iter().find(|t| t.name == name).unwrap();
        let (vocal, mouth) = (find("歌"), song.tracks.iter().find(|t| t.name == "口" && t.parent_group_id == Some(find("立ち絵").id)).unwrap());
        assert_eq!(song.mod_sources.iter().map(|m| (m.id, m.owner_track_id)).collect::<Vec<_>>(), [(mouth.mod_routings[0].source_id, mouth.id)]);
        let lyric = song.clip_contents[&mouth.clips[1].content_id].text().unwrap().lyric_track;
        assert_eq!(lyric, Some(vocal.id));
    }

    /// 同じ名前は確認してから置き換える。改名・検索・削除は一覧に出る。
    #[test]
    fn overwrite_asks_first_and_the_list_can_be_managed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = headless_app_with_data_root(&tmp.path().join("appdata"));
        tachie(&mut app, &tmp.path().join("media"));
        save_as(&mut app, vec![GROUP], "A");
        save_as(&mut app, vec![VOCAL], "A");
        assert!(matches!(&app.ui_ephemeral.track_preset_dialog, Some(TrackPresetDialog::Save(d)) if d.confirm_overwrite));
        assert_eq!(presets(&app)[0].tracks, ["立ち絵", "口"], "聞いている間は前のまま");
        send(&mut app, TrackPresetEvent::ConfirmSave);
        let list = presets(&app);
        assert_eq!((list.len(), &list[0].tracks[..]), (1, &["歌".to_string()][..]));

        let id = list[0].id;
        send(&mut app, TrackPresetEvent::Browse { above: None });
        send(&mut app, TrackPresetEvent::BeginRename(id));
        send(&mut app, TrackPresetEvent::SetRename("B".into()));
        send(&mut app, TrackPresetEvent::CommitRename);
        assert_eq!(presets(&app)[0].name, "B");
        send(&mut app, TrackPresetEvent::SetQuery("無い".into()));
        let Some(TrackPresetDialog::Browse(d)) = &app.ui_ephemeral.track_preset_dialog else { panic!() };
        assert!(d.visible().is_empty());
        // 確認の途中の Esc は確認だけをやめる。
        send(&mut app, TrackPresetEvent::AskDelete(id));
        send(&mut app, TrackPresetEvent::Close);
        assert!(app.ui_ephemeral.track_preset_dialog.is_some());
        send(&mut app, TrackPresetEvent::Delete(id));
        assert!(presets(&app).is_empty());
    }

    /// 素材が見つからなければ保存せず、上書きなら前のものを残す。
    #[test]
    fn a_missing_file_fails_the_save_and_keeps_the_old_preset() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = headless_app_with_data_root(&tmp.path().join("appdata"));
        let media = tmp.path().join("media");
        tachie(&mut app, &media);
        save_as(&mut app, vec![VOCAL], "A");
        std::fs::remove_file(media.join("a/体.png")).unwrap();
        save_as(&mut app, vec![GROUP], "A");
        send(&mut app, TrackPresetEvent::ConfirmSave);
        assert!(app.ui_ephemeral.status_message.contains("見つかりません"), "{}", app.ui_ephemeral.status_message);
        assert_eq!(presets(&app)[0].tracks, ["歌"]);
        let root = app.ui_prefs.app_dirs.as_ref().unwrap().track_presets_dir();
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 1, "書きかけを残さない");
    }
}
