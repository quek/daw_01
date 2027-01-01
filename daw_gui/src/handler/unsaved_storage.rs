//! handler::unsaved_storage — 取り込み / 生成したメディアの置き場 ([`crate::media_dest`]) の解決と、
//! 未保存の文書の置き場 ([`crate::unsaved_place`]) の持ち主としての操作 (書く前の使用中の記録 / 保存した曲の印と
//! 引き継ぎ / 別の文書の置き場から運んできた媒体の複製 / 保存後・破棄時の後始末)。

use std::path::{Path, PathBuf};

use common::app_dirs::AppDirs;
use common::model::{AudioSourcePath, ImageSourcePath, MediaManifest, Song, VideoSourcePath};

use crate::media_dest::{MediaDest, MediaPool, TransferMode};
use crate::state::{AppData, SongDoc};
use crate::unsaved_place::{Mark, UnsavedPlace};

impl AppData {
    /// 保存済みプロジェクトのディレクトリ (`samples/` の親)。未保存なら `None`。
    pub(crate) fn project_dir(&self) -> Option<PathBuf> {
        self.cur.song_doc.file_path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf))
    }

    /// 取り込み / 生成したメディアの置き場 ([`crate::media_dest`])。未保存なら **この文書の置き場** を
    /// 使用中と記録してから返す (起動時の掃除や別プロセスに消させない)。未保存の置き場は注入された
    /// `app_dirs` からだけ引く。置き場が無い / 使えなければ `what` を付けて status に出して `None`。
    pub(crate) fn media_dest(&mut self, pool: MediaPool, what: &str) -> Option<MediaDest> {
        if let Some(dir) = self.project_dir() {
            return Some(MediaDest::bundle(&dir, pool));
        }
        let Some(dirs) = self.ui_prefs.app_dirs.clone() else {
            self.ui_ephemeral.status_message = format!("{what}: {}", crate::media_dest::NO_UNSAVED_DIR);
            return None;
        };
        let place = &mut self.cur.song_doc.unsaved;
        if let Err(e) = place.claim(&dirs) {
            self.ui_ephemeral.status_message = format!("{what}: {e}");
            return None;
        }
        Some(MediaDest::unsaved(pool.unsaved_dir(&dirs, place.id())))
    }

    /// 別の文書から運んできた媒体の写し (clipboard / タブ間ドラッグ) のうち、**別の文書の未保存の
    /// 置き場** か、別のプロジェクトのフォルダか、トラックプリセットの中にあるものをこの文書の置き場 (保存済みなら bundle) へ複製し、写しのパスを張り替える。
    ///
    /// 置き場も bundle もその文書のもの (保存で自分の bundle へ移し、自分が使わなくなれば消す) なので、パスを
    /// 借りたまま取り込むと、持ち主の保存 / 破棄で貼り先の音源が消える。複製できなかったもの
    /// (元が既に無い) はパスを変えない (decode が「見つからない」を出す)。戻り値 = 複製が
    /// 要るものを全部複製できたか。
    pub(crate) fn adopt_foreign_media(&mut self, media: &mut MediaManifest) -> bool {
        let Some(dirs) = self.ui_prefs.app_dirs.clone() else { return true };
        let own = self.cur.song_doc.unsaved.id();
        let saved = self.project_dir().is_some();
        // 自分の置き場のもの (Move) は、未保存なら自分の持ち物のまま。保存済みなら置き場はもう
        // 使わない (保存後に出来上がった Bounce の出力など) ので bundle へ運ぶ。
        let mut all_copied = true;
        let foreign = |pool: MediaPool, abs: &Path| match pool.transfer_mode(abs, &dirs, own) {
            Some(TransferMode::Copy) => true,
            Some(TransferMode::Move) => saved,
            None => MediaPool::of_bundle(abs).is_some(),
        };
        for (_, a) in &mut media.audio {
            let AudioSourcePath::Absolute(abs) = &a.path else { continue };
            let pool = MediaPool::of_unsaved_audio(abs, &dirs).or_else(|| MediaPool::of_bundle(abs)).unwrap_or(MediaPool::Samples);
            if !foreign(pool, abs) {
                continue;
            }
            match self.copy_into_own_storage(abs, pool) {
                Some((dest, name)) => a.path = dest.audio_path(&name),
                None => all_copied = false,
            }
        }
        for (_, v) in &mut media.video {
            let VideoSourcePath::Absolute(abs) = &v.path else { continue };
            if !foreign(MediaPool::Samples, abs) {
                continue;
            }
            match self.copy_into_own_storage(abs, MediaPool::Samples) {
                Some((dest, name)) => v.path = dest.video_path(&name),
                None => all_copied = false,
            }
        }
        for (_, i) in &mut media.image {
            let ImageSourcePath::Absolute(abs) = &i.path else { continue };
            if !foreign(MediaPool::Images, abs) {
                continue;
            }
            match self.copy_into_own_storage(abs, MediaPool::Images) {
                Some((dest, name)) => i.path = dest.image_path(&name),
                None => all_copied = false,
            }
        }
        all_copied
    }

    /// `src` をこの文書の `pool` の置き場へ同じ名前で複製する (名前は内容 hash / 一意な Bounce 名
    /// なので、既にあれば同じもの)。
    fn copy_into_own_storage(&mut self, src: &Path, pool: MediaPool) -> Option<(MediaDest, String)> {
        let name = src.file_name()?.to_str()?.to_string();
        let dest = self.media_dest(pool, "貼り付けた素材の複製")?;
        let dir = dest.dir();
        let copied = std::fs::create_dir_all(&dir)
            .and_then(|()| common::atomic_file::copy_new(src, &dir.join(&name)));
        match copied {
            Ok(_) => Some((dest, name)),
            Err(e) => {
                tracing::warn!(error = %e, src = %src.display(), "failed to copy pasted media from another document");
                self.ui_ephemeral.status_message =
                    format!("貼り付けた素材を複製できません ({}): {e}", src.display());
                None
            }
        }
    }

    /// この文書の未保存の置き場のフォルダ (作ってあるかは問わない)。
    pub(crate) fn own_unsaved_place_dirs(&self, dirs: &AppDirs) -> [PathBuf; 2] {
        MediaPool::unsaved_dirs(dirs, self.cur.song_doc.unsaved.id())
    }

    /// live か undo / redo のどれかの媒体が `place` の中のファイルを指しているか。
    pub(crate) fn doc_references_inside(&self, place: &[PathBuf]) -> bool {
        let doc = &self.cur.song_doc;
        std::iter::once(doc.song())
            .chain(doc.history_songs())
            .any(|song| crate::media_bundle::references_inside(song, place))
    }

    /// 保存済みの文書の未保存の置き場を、live / undo / redo のどれも指さず、進行中の Bounce / Glue / 録音も書いて
    /// いなければ消す (保存の後は `written` = 書いた曲 / [`Self::settle_unsaved_place_of_saved_doc`])。指すものが残っていれば置き場ごと
    /// 残す — 保存で運べなかった実体 (Bounce / Sampler の出力はほかに実体が無い) や、オフライン描画中の保存で
    /// 書き換えられなかった live の参照先。残った参照は sidecar の autosave の前か次の保存で運ばれる。
    /// 印の付いた曲のファイルか控えがまだ要るときも残す ([`UnsavedPlace::release`])。
    pub(crate) fn release_unsaved_place_if_unreferenced(&mut self, written: Option<(&Path, &Song)>) {
        let Some(dirs) = self.ui_prefs.app_dirs.clone() else { return };
        let place = self.own_unsaved_place_dirs(&dirs);
        let writing = self.in_flight_outputs().any(|p| place.iter().any(|d| p.starts_with(d)));
        if !writing && !self.doc_references_inside(&place) {
            self.cur.song_doc.unsaved.release(&dirs, written);
        }
    }

    /// 保存済みの曲 `daw` (かその控え) に置き場を指す参照を書く前に、置き場に印を付ける ([`UnsavedPlace::mark`])。
    pub(crate) fn mark_unsaved_place(&mut self, daw: &Path) -> std::io::Result<bool> {
        let Some(dirs) = self.ui_prefs.app_dirs.as_ref() else { return Ok(false) };
        let mark = Mark { project_id: self.cur.song_doc.song().project_id, daw: daw.to_path_buf() };
        self.cur.song_doc.unsaved.mark(dirs, mark).inspect_err(|e| {
            tracing::error!(error = %e, daw = %daw.display(), "cannot mark the unsaved media place as used by this project");
        })
    }

    /// 保存先 `daw` のある曲を据える前: 前の保存で運べずに置き場に残った素材へ `song` を向け直し、その置き場を引き継ぐ
    /// (次の保存が bundle へ運んで置き場を片付ける)。未保存にはしない — 保存せずに閉じても、素材は置き場に残る。
    /// 使用中の置き場と、復元か破棄をまだ選んでいない recovery の置き場は引き継がない (保存では複製する)。
    pub(crate) fn take_over_marked_place(&mut self, song: &mut Song, daw: &Path) -> Option<UnsavedPlace> {
        let (dirs, dir) = (self.ui_prefs.app_dirs.clone()?, daw.parent()?);
        let mut marked = crate::unsaved_place::marked_places(&dirs);
        // 同じ素材が別の曲の置き場にもあれば、この曲の印のある方。
        marked.sort_by_key(|id| !crate::unsaved_place::marks(&dirs, *id).is_ok_and(|m| m.iter().any(|m| m.daw == daw)));
        crate::media_bundle::relink_to_bundle(song, dir, &dirs);
        crate::media_bundle::relink_to_places(song, dir, &dirs, &marked);
        let id = marked
            .into_iter()
            .find(|id| crate::media_bundle::references_inside(song, &MediaPool::unsaved_dirs(&dirs, *id)))?;
        // 同じ曲をこのタブで開いていて、もう引き継いでいる。
        if self.cur.song_doc.unsaved.id() == id && self.cur.song_doc.unsaved.is_claimed() {
            return Some(std::mem::take(&mut self.cur.song_doc.unsaved));
        }
        if common::recovery::recovery_path_for(&dirs.recovery_dir(), id).exists() {
            return None;
        }
        UnsavedPlace::adopt(&dirs, id)
            .inspect_err(|e| tracing::warn!(error = %e, %id, daw = %daw.display(), "cannot take over the unsaved media place"))
            .ok()
    }

    /// アクティブなタブの文書を別の文書で置き換える前 (Open / recovery の復元): 置き換えられる
    /// 文書の未保存の間の autosave と素材の置き場を消し、`next` (復元する recovery の置き場) が
    /// あれば差し替える。
    pub(crate) fn retire_replaced_unsaved_storage(&mut self, next: Option<UnsavedPlace>) {
        self.cur.recording.retire_unwritten_takes();
        let Some(dirs) = self.ui_prefs.app_dirs.clone() else { return };
        Self::retire_unsaved_storage(&dirs, &mut self.cur.song_doc);
        if let Some(next) = next {
            self.cur.song_doc.unsaved = next;
        }
    }

    /// 文書を捨てるとき (閉じる / 終了 / 置き換え) の共通部分: `recovery/<id>.autosave.daw` を消し、
    /// 未保存の置き場を、印の付いた曲が要らなければ消す。autosave が先 — 間で落ちても中身の欠けた復元候補を残さない
    /// (持ち主の記録が無くなった置き場は起動時の掃除が拾う)。
    pub(crate) fn retire_unsaved_storage(dirs: &AppDirs, doc: &mut SongDoc) {
        let autosave = common::recovery::recovery_path_for(&dirs.recovery_dir(), doc.unsaved.id());
        Self::remove_autosave_file(&autosave, "session autosave");
        doc.unsaved.release(dirs, None);
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use common::app_dirs::AppDirs;
    use common::model::{AudioSourcePath, ClipKey};
    use common::audio_take::{AudioTakeResult, AudioTakeSegment, AudioTakesFinished};
    use common::recovery::{DocId, lock_path_for, recovery_path_for, scan_kept_sidecars, sidecar_for, used_by_path_for};

    use crate::app_types::{BounceMode, ImportTrackTarget};
    use crate::media_dest::MediaPool;
    use crate::state::AppData;
    use crate::test_support::headless_app_with_data_root;
    use crate::handler::audio_rec::{PendingAudioTake, PendingTakeTrack};
    use crate::unsaved_place::{ClaimError, Mark, UnsavedPlace};

    fn write_wav(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..4_800 {
            w.write_sample((i % 1_000) as i16).unwrap();
        }
        w.finalize().unwrap();
    }

    fn touch(p: PathBuf) -> PathBuf {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"x").unwrap();
        p
    }

    /// アクティブなタブの (唯一の) 音源の絶対パス。
    fn source_path(app: &AppData) -> PathBuf {
        let song = app.cur.song_doc.song();
        let (_, source) = song.media.audio_sources.iter().next().expect("audio source");
        match &source.path {
            AudioSourcePath::Absolute(p) => p.clone(),
            other => panic!("expected Absolute, got {other:?}"),
        }
    }

    fn import(app: &mut AppData, wav: &Path) -> PathBuf {
        app.action_import_audio(vec![wav.to_path_buf()], ImportTrackTarget::NoHint, None);
        assert!(app.ui_ephemeral.status_message.contains("完了"), "{}", app.ui_ephemeral.status_message);
        source_path(app)
    }

    fn save(app: &mut AppData, daw: &Path) {
        std::fs::create_dir_all(daw.parent().unwrap()).unwrap();
        let epoch = app.cur.song_doc.edit_epoch();
        let snapshot = Box::new(app.cur.song_doc.song().clone());
        app.finish_save(snapshot, daw.to_path_buf(), epoch, None);
        assert!(daw.exists(), "saved: {}", app.ui_ephemeral.status_message);
    }

    /// 置き場のフォルダかロックファイルか印が 1 つでも残っているか。
    fn place_exists(dirs: &AppDirs, id: DocId) -> bool {
        MediaPool::UNSAVED_ROOTS.iter().any(|p| p.unsaved_dir(dirs, id).exists())
            || lock_path_for(&dirs.recovery_dir(), id).exists()
            || used_by_path_for(&dirs.recovery_dir(), id).exists()
    }

    /// 取り込んで autosave を書いた未保存の文書を残し、プロセスが落ちたのと同じ状態にする
    /// (drop で OS のロックは外れ、ファイルは残る)。
    fn crashed_unsaved_doc(dirs: &AppDirs, wav: &Path) -> (DocId, PathBuf, PathBuf) {
        let mut app = headless_app_with_data_root(dirs.root());
        let imported = import(&mut app, wav);
        app.cur.song_doc.last_autosave = Instant::now() - Duration::from_secs(61);
        app.maybe_autosave();
        crate::autosave_writer::writer().wait_idle();
        let id = app.cur.song_doc.unsaved.id();
        let autosave = recovery_path_for(&dirs.recovery_dir(), id);
        assert!(autosave.exists());
        (id, imported, autosave)
    }

    /// 2 つの未保存タブが同じ内容の素材を取り込むと、それぞれ自分の置き場に持つ。片方を保存して
    /// 自分の置き場を bundle へ移し置き場を消しても、もう片方は読めて保存もできる。
    #[test]
    fn saving_one_unsaved_tab_keeps_the_other_tabs_copy_of_the_same_media() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("kick.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut app = headless_app_with_data_root(dirs.root());
        let (a_key, a) = (app.cur.key, app.cur.song_doc.unsaved.id());
        let in_a = import(&mut app, &wav);
        app.new_tab().unwrap();
        let (b_key, b) = (app.cur.key, app.cur.song_doc.unsaved.id());
        let in_b = import(&mut app, &wav);
        assert!(in_a.starts_with(MediaPool::Samples.unsaved_dir(&dirs, a)), "{}", in_a.display());
        assert!(in_b.starts_with(MediaPool::Samples.unsaved_dir(&dirs, b)), "{}", in_b.display());

        app.switch_tab(a_key);
        let proj_a = tmp.path().join("a");
        save(&mut app, &proj_a.join("a.daw"));
        let name = in_a.file_name().unwrap();
        assert!(proj_a.join("samples").join(name).exists(), "A の bundle へ移った");
        assert!(!place_exists(&dirs, a), "A の置き場は消えた");

        app.switch_tab(b_key);
        assert!(crate::import_audio::decode_audio(&in_b).is_ok(), "B の音源はまだ読める");
        let proj_b = tmp.path().join("b");
        save(&mut app, &proj_b.join("b.daw"));
        assert!(proj_b.join("samples").join(name).exists(), "B も保存できる");
        assert!(!place_exists(&dirs, b));
    }

    /// 別の未保存タブの置き場から運んできた素材は、貼り先の置き場 (保存済みなら bundle) へ
    /// 複製してから指す。持ち主を保存せずに閉じて置き場が消えても、貼り先の音源は残る。
    #[test]
    fn media_pasted_from_another_unsaved_tab_is_copied_into_this_documents_storage() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("snare.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut app = headless_app_with_data_root(dirs.root());
        let (a_key, a) = (app.cur.key, app.cur.song_doc.unsaved.id());
        let in_a = import(&mut app, &wav);
        let track = &app.cur.song_doc.song().tracks[0];
        let key = ClipKey { track_id: track.id, clip_id: track.clips[0].id };
        let (envelope, _, _) = app.clips_copy_envelope(&[key]).unwrap();
        let crate::clipboard::ClipboardPayload::Clips(clips) = envelope.payload else { unreachable!() };
        let paste = |app: &mut AppData| {
            let track_id = app.cur.song_doc.song().tracks[0].id;
            let n = app.paste_clips_at(clips.clone(), envelope.source_project_id, track_id, 0.0, &envelope.media);
            assert_eq!(n, 1, "{}", app.ui_ephemeral.status_message);
        };

        app.new_tab().unwrap();
        let b = app.cur.song_doc.unsaved.id();
        paste(&mut app);
        let in_b = source_path(&app);
        assert!(in_b.starts_with(MediaPool::Samples.unsaved_dir(&dirs, b)), "{}", in_b.display());

        app.new_tab().unwrap();
        let proj_c = tmp.path().join("c");
        app.cur.song_doc.file_path = Some(proj_c.join("c.daw"));
        paste(&mut app);
        let name = in_a.file_name().unwrap();
        let (_, source) = app.cur.song_doc.song().media.audio_sources.iter().next().unwrap();
        assert_eq!(source.path, AudioSourcePath::ProjectRelative(PathBuf::from("samples").join(name)));
        assert!(proj_c.join("samples").join(name).exists());

        app.close_tab_now(a_key);
        assert!(!in_a.exists() && !place_exists(&dirs, a), "閉じた A の置き場は消えた");
        assert!(crate::import_audio::decode_audio(&in_b).is_ok(), "B の音源は残る");
    }

    /// 保存済みのプロジェクトから貼った素材は、貼ったときに貼り先へ複製する。元のプロジェクトが使わなくなって保存で
    /// 片付けても、貼り先の音源は残る。複製せずに貼ってあった曲も、保存すれば自分のフォルダを指す。
    #[test]
    fn media_pasted_from_a_saved_project_survives_its_sweep() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("snare.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut app = headless_app_with_data_root(dirs.root());
        let a_key = app.cur.key;
        import(&mut app, &wav);
        let daw_a = tmp.path().join("a").join("a.daw");
        save(&mut app, &daw_a);
        let only_source = |app: &AppData| app.cur.song_doc.song().media.audio_sources.values().next().unwrap().path.clone();
        let AudioSourcePath::ProjectRelative(rel) = only_source(&app) else { panic!("bundle の中") };
        let in_a = daw_a.with_file_name("").join(&rel);
        let track = &app.cur.song_doc.song().tracks[0];
        let key = ClipKey { track_id: track.id, clip_id: track.clips[0].id };
        let (envelope, _, _) = app.clips_copy_envelope(&[key]).unwrap();
        let crate::clipboard::ClipboardPayload::Clips(clips) = envelope.payload else { unreachable!() };

        app.new_tab().unwrap();
        let b_key = app.cur.key;
        let daw_b = tmp.path().join("b").join("b.daw");
        save(&mut app, &daw_b);
        let track_id = app.cur.song_doc.song().tracks[0].id;
        assert_eq!(app.paste_clips_at(clips, envelope.source_project_id, track_id, 0.0, &envelope.media), 1);
        assert_eq!(only_source(&app), AudioSourcePath::ProjectRelative(rel.clone()));
        let in_b = daw_b.with_file_name("").join(&rel);
        assert!(in_b.exists(), "保存する前に、もう複製してある");

        // 元を指したまま貼ってあった曲。
        std::fs::remove_file(&in_b).unwrap();
        app.edit_song(|song| {
            song.media.audio_sources.values_mut().next().unwrap().path = AudioSourcePath::Absolute(in_a.clone());
        });
        save(&mut app, &daw_b);
        assert_eq!(only_source(&app), AudioSourcePath::ProjectRelative(rel.clone()));
        let saved = common::project::load_project(&daw_b).unwrap().song;
        assert_eq!(saved.media.audio_sources.values().next().unwrap().path, AudioSourcePath::ProjectRelative(rel));

        app.switch_tab(a_key);
        app.edit_song(|song| song.tracks[0].clips.clear());
        let daw_empty = app.cur.song_doc.song().clone();
        app.cur.song_doc.replace_song(daw_empty);
        save(&mut app, &daw_a);
        assert!(!in_a.exists(), "前提: 元のプロジェクトは片付けた");
        app.switch_tab(b_key);
        assert!(crate::import_audio::decode_audio(&in_b).is_ok(), "貼り先の音源は残る");
    }

    /// 落ちた後: recovery が残っていれば起動時の掃除は置き場を残し、復元は id ごと引き継ぐ
    /// (autosave は消さず、未保存にする)。復元した文書を閉じると autosave も置き場も消える。
    #[test]
    fn restore_adopts_the_crashed_documents_place_and_closing_removes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("hat.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let (id, imported, autosave) = crashed_unsaved_doc(&dirs, &wav);

        let mut app = headless_app_with_data_root(dirs.root());
        assert!(imported.exists(), "recovery が持ち主なので掃除しない");
        assert_eq!(app.ui_ephemeral.recovery_candidates, vec![autosave.clone()]);
        app.restore_recovery(autosave.clone());
        assert_eq!(app.cur.song_doc.unsaved.id(), id);
        assert_eq!(source_path(&app), imported);
        assert!(autosave.exists(), "復元しただけでは控えを消さない");
        assert!(app.cur.song_doc.is_dirty(), "中身は保存先に書かれていない");
        assert!(
            matches!(UnsavedPlace::adopt(&dirs, id), Err(ClaimError::Busy)),
            "別のプロセスは同じ置き場を引き継げない"
        );

        let key = app.cur.key;
        app.close_tab_now(key);
        assert!(!autosave.exists() && !imported.exists() && !place_exists(&dirs, id));
    }

    /// 保存で bundle へ運べなかった素材 (保存先の容量不足など) は置き場に残し、live も置き場を指したまま
    /// にする (鳴り続け、`*` のまま次の保存でやり直す)。置き場ごと消すと、Bounce / Sampler の出力のように
    /// ほかに実体の無いものが消える。
    #[test]
    fn media_that_fails_to_reach_the_bundle_stays_in_the_place_and_keeps_playing() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("clap.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut app = headless_app_with_data_root(dirs.root());
        let id = app.cur.song_doc.unsaved.id();
        let in_place = import(&mut app, &wav);
        let proj = tmp.path().join("p");
        // `samples/` をファイルにして、bundle へ運べない保存先にする。
        let blocker = touch(proj.join("samples"));
        save(&mut app, &proj.join("p.daw"));
        assert!(in_place.exists(), "運べなかった実体は置き場に残る");
        assert_eq!(source_path(&app), in_place, "live は置き場を指したまま (鳴り続ける)");
        assert!(app.cur.song_doc.is_dirty(), "保存したファイルには入っていない");

        std::fs::remove_file(blocker).unwrap();
        save(&mut app, &proj.join("p.daw"));
        assert!(proj.join("samples").join(in_place.file_name().unwrap()).exists());
        assert!(!place_exists(&dirs, id), "運べたら置き場は消える");
        assert!(!app.cur.song_doc.is_dirty());
    }

    /// Bounce の最中に保存した: Song が凍っていて live を書き換えられないので、置き場の実体は移さずに複製する
    /// (保存したファイルは bundle の複製を、live は置き場の実体を指して鳴り、bundle の掃除も複製を消さない)。
    /// 焼き上がった出力も含めて、sidecar の autosave を書く前に bundle へ移って置き場が消える。
    #[test]
    fn saving_during_a_bounce_settles_the_place_before_the_sidecar_autosave() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("ride.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut app = headless_app_with_data_root(dirs.root());
        let id = app.cur.song_doc.unsaved.id();
        let in_place = import(&mut app, &wav);
        let track = &app.cur.song_doc.song().tracks[0];
        let key = ClipKey { track_id: track.id, clip_id: track.clips[0].id };
        app.bounce_clips(key, BounceMode::InPlace);
        let out = app.cur.pipc.pending_clip_fx_bounce.as_ref().expect("bounce started").out_path.clone();
        assert!(out.starts_with(MediaPool::Bounce.unsaved_dir(&dirs, id)), "{}", out.display());

        let (proj, daw) = (tmp.path().join("p"), tmp.path().join("p").join("p.daw"));
        save(&mut app, &daw);
        assert!(proj.join("samples").join(in_place.file_name().unwrap()).exists(), "保存したファイルの参照先");
        assert!(crate::import_audio::decode_audio(&source_path(&app)).is_ok(), "live が指す実体も残っている");

        write_wav(&out); // engine の offline render が書き終えた
        app.handle_bounce_clip_fx_complete(out, key.track_id, key.clip_id, None, 4_800);
        assert!(app.cur.song_doc.is_dirty(), "焼き上がりは保存していない編集");
        app.cur.song_doc.last_autosave = Instant::now() - Duration::from_secs(61);
        app.maybe_autosave();
        crate::autosave_writer::writer().wait_idle();
        let sidecar = common::project::load_project(common::recovery::sidecar_for(&daw)).unwrap().song;
        for song in [app.cur.song_doc.song(), &sidecar] {
            for source in song.media.audio_sources.values() {
                let AudioSourcePath::ProjectRelative(rel) = &source.path else {
                    panic!("still outside the bundle: {:?}", source.path);
                };
                assert!(proj.join(rel).exists(), "{}", rel.display());
            }
        }
        assert!(!place_exists(&dirs, id), "置き場は消えた: {}", app.ui_ephemeral.status_message);
    }

    /// 2 つ選んだ Bounce の、1 つ目が焼けて 2 つ目を焼いている状態。返すのは 2 つのクリップ。
    fn bounce_two_and_finish_the_first(app: &mut AppData) -> [ClipKey; 2] {
        let track_id = app.cur.song_doc.song().tracks[0].id;
        app.edit_song(|song| {
            let mut second = song.tracks[0].clips[0].clone();
            (second.id, second.start_beat) = (0, 32.0);
            second.content_id = song.fork_content(second.content_id);
            song.place_clip(track_id, second);
        });
        let keys = [0, 1].map(|i| ClipKey { track_id, clip_id: app.cur.song_doc.song().tracks[0].clips[i].id });
        app.handle_event(crate::app::AppEvent::SetTimeSelection {
            start_beat: 0.0,
            end_beat: 64.0,
            lanes: vec![common::model::LaneRef::Track(track_id)],
        });
        app.bounce_clips(keys[0], BounceMode::InPlace);
        finish_render(app, keys[0]);
        keys
    }

    fn finish_render(app: &mut AppData, key: ClipKey) {
        let pending = app.cur.pipc.pending_clip_fx_bounce.as_ref().expect("rendering");
        assert_eq!(pending.source, key);
        let out = pending.out_path.clone();
        write_wav(&out);
        app.handle_bounce_clip_fx_complete(out, key.track_id, key.clip_id, None, 4_800);
    }

    /// Bounce の途中で終了したら、焼き終えて置くのを待っている WAV も書きかけの WAV も残さない。曲が指す WAV は消さない。
    #[test]
    fn quitting_during_a_bounce_removes_only_the_unplaced_output() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("ride.wav");
        write_wav(&wav);
        let mut app = headless_app_with_data_root(AppDirs::under(tmp.path().join("appdata")).root());
        import(&mut app, &wav);
        let daw = tmp.path().join("p").join("p.daw");
        save(&mut app, &daw);
        let track = &app.cur.song_doc.song().tracks[0];
        let key = ClipKey { track_id: track.id, clip_id: track.clips[0].id };
        app.bounce_clips(key, BounceMode::InPlace);
        finish_render(&mut app, key);
        save(&mut app, &daw);
        let bounce = daw.with_file_name("bounce");
        let files = || std::fs::read_dir(&bounce).unwrap().map(|e| e.unwrap().path()).collect::<Vec<_>>();
        let placed = files();
        assert_eq!(placed.len(), 1);

        bounce_two_and_finish_the_first(&mut app);
        assert_eq!(files().len(), 3, "置いた 1 つ + 焼き終えた 1 つ + 書きかけ 1 つ");
        app.handle_event(crate::app::AppEvent::Quit(crate::shutdown::QuitRequest::automated(0)));
        assert_eq!(files().len(), 3, "daw_audio が終わるまでは消さない");
        // 期限切れ (daw_audio がまだ書いているかもしれない) なら残す。
        app.cur.transport.export_stage = Some(crate::app_types::ExportStage::VideoRender { done: 0, total: 1 });
        app.shutdown = Default::default();
        app.shutdown.begin(0, Instant::now() - crate::shutdown::DRAIN_TIMEOUT);
        app.poll_shutdown();
        assert!(app.shutdown.forced() && files().len() == 3);

        app.cur.transport.export_stage = None;
        app.shutdown = Default::default();
        app.shutdown.begin(0, Instant::now());
        app.poll_shutdown();
        assert!(app.shutdown.is_finished() && !app.shutdown.forced());
        assert_eq!(files(), placed);
    }

    /// 焼いている間に別のフォルダへ Save As しても、焼いた音は新しい bundle の中に在る。
    #[test]
    fn save_as_during_a_bounce_brings_the_baked_audio_along() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("ride.wav");
        write_wav(&wav);
        let mut app = headless_app_with_data_root(AppDirs::under(tmp.path().join("appdata")).root());
        import(&mut app, &wav);
        save(&mut app, &tmp.path().join("a").join("p.daw"));
        let keys = bounce_two_and_finish_the_first(&mut app);
        let moved = tmp.path().join("b");
        save(&mut app, &moved.join("p.daw"));
        finish_render(&mut app, keys[1]);
        let song = app.cur.song_doc.song();
        for key in keys {
            let content = &song.clip_contents[&song.clip_by_key(key).unwrap().content_id];
            let common::model::ClipContent::Audio(audio) = content else { panic!("audio") };
            let path = song.media.audio_sources[&audio.events[0].source_id].path.resolve(Some(&moved)).unwrap();
            assert!(path.starts_with(moved.join("bounce")) && path.exists(), "{}", path.display());
        }
    }

    /// 残りを待つ間に編集されたクリップには、焼いた音を置かない (編集を古い音で上書きしない)。残りは置く。
    #[test]
    fn a_clip_edited_while_the_rest_waits_keeps_the_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("ride.wav");
        write_wav(&wav);
        let mut app = headless_app_with_data_root(AppDirs::under(tmp.path().join("appdata")).root());
        import(&mut app, &wav);
        let keys = bounce_two_and_finish_the_first(&mut app);
        // 描画中は Song が凍るので、合成 / 読み込み待ちと同じく描画の外で編集する。
        let rendering = app.cur.pipc.pending_clip_fx_bounce.take();
        app.edit_song(|song| song.track_by_id_mut(keys[0].track_id).unwrap().clip_by_id_mut(keys[0].clip_id).unwrap().start_beat = 1.0);
        app.cur.pipc.pending_clip_fx_bounce = rendering;
        let contents = |app: &AppData| {
            let song = app.cur.song_doc.song();
            keys.map(|k| song.clip_contents[&song.clip_by_key(k).unwrap().content_id].clone())
        };
        let before = contents(&app);
        finish_render(&mut app, keys[1]);
        let after = contents(&app);
        assert_eq!(before[0], after[0], "編集したクリップは元のまま");
        assert_ne!(before[1], after[1], "もう片方は焼いた音になる");
        assert!(app.ui_ephemeral.status_message.contains("待つ間に編集された"), "{}", app.ui_ephemeral.status_message);
    }

    /// 一時フォルダ・データの場所・音源 1 つを取り込んだ未保存の文書。
    fn imported() -> (tempfile::TempDir, AppDirs, AppData, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("ride.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut app = headless_app_with_data_root(dirs.root());
        let in_place = import(&mut app, &wav);
        (tmp, dirs, app, in_place)
    }

    /// 書き出しの最中に控えを書いて、プロセスが落ちる。
    fn crash_while_exporting(mut app: AppData) {
        app.cur.transport.export_stage = Some(crate::app_types::ExportStage::VideoRender { done: 0, total: 1 });
        app.write_autosave();
        crate::autosave_writer::writer().wait_idle();
    }

    /// `daw` を開き、控えがあれば復元する。
    fn reopen(dirs: &AppDirs, daw: &Path) -> AppData {
        let mut app = headless_app_with_data_root(dirs.root());
        app.open_path_in_tab(daw.to_path_buf());
        assert_eq!(app.cur.song_doc.file_path.as_deref(), Some(daw), "{}", app.ui_ephemeral.status_message);
        if let Some(kept) = scan_kept_sidecars(daw).pop() {
            app.restore_recovery(kept);
        }
        app
    }

    /// アクティブな曲の音源が全部、`dir` に保存された曲として読める。
    #[track_caller]
    fn assert_audio_is_there(app: &AppData, dir: &Path) {
        for source in app.cur.song_doc.song().media.audio_sources.values() {
            let path = source.path.resolve(Some(dir)).unwrap();
            assert!(crate::import_audio::decode_audio(&path).is_ok(), "{}", path.display());
        }
    }

    /// 保存すると素材が全部 bundle へ入り、置き場も印も残らない。
    #[track_caller]
    fn assert_saving_settles(app: &mut AppData, dirs: &AppDirs, id: DocId, daw: &Path) {
        save(app, daw);
        let dir = daw.parent().unwrap();
        for source in app.cur.song_doc.song().media.audio_sources.values() {
            assert!(matches!(source.path, AudioSourcePath::ProjectRelative(_)), "{:?}", source.path);
        }
        assert_audio_is_there(app, dir);
        assert!(!place_exists(dirs, id), "{}", app.ui_ephemeral.status_message);
    }

    /// Bounce の最中に保存し、焼き上がった後の書き出しの最中に落ちた: 焼いた音は置き場にしか無い。
    #[test]
    fn audio_baked_after_the_save_survives_a_crash_during_the_next_render() {
        let (tmp, dirs, mut app, _) = imported();
        let id = app.cur.song_doc.unsaved.id();
        let daw = tmp.path().join("p").join("p.daw");
        let track = &app.cur.song_doc.song().tracks[0];
        let key = ClipKey { track_id: track.id, clip_id: track.clips[0].id };
        app.bounce_clips(key, BounceMode::InPlace);
        save(&mut app, &daw);
        finish_render(&mut app, key);
        crash_while_exporting(app);
        assert!(sidecar_for(&daw).exists());

        let mut app = reopen(&dirs, &daw);
        assert!(source_path(&app).starts_with(MediaPool::Bounce.unsaved_dir(&dirs, id)), "控えの中身");
        assert_audio_is_there(&app, daw.parent().unwrap());
        assert_saving_settles(&mut app, &dirs, id, &daw);
    }

    /// 書き出しの最中に保存し、編集して、次の書き出しの最中に落ちた: 素材は bundle に写しがあるので、置き場は起動時に
    /// 片付き、復元した曲は bundle の方を指す。
    #[test]
    fn media_copied_into_the_bundle_is_found_after_a_crash() {
        let (tmp, dirs, mut app, in_place) = imported();
        let id = app.cur.song_doc.unsaved.id();
        let daw = tmp.path().join("p").join("p.daw");
        app.cur.transport.export_stage = Some(crate::app_types::ExportStage::VideoRender { done: 0, total: 1 });
        save(&mut app, &daw);
        assert!(in_place.exists());
        app.cur.transport.export_stage = None;
        app.edit_song(|song| song.tracks[0].name = "renamed".into());
        crash_while_exporting(app);

        let mut app = reopen(&dirs, &daw);
        assert_eq!(app.cur.song_doc.song().tracks[0].name, "renamed");
        assert!(!place_exists(&dirs, id));
        assert_audio_is_there(&app, daw.parent().unwrap());
        assert_saving_settles(&mut app, &dirs, id, &daw);
    }

    /// 保存で bundle へ運べなかった素材は、控えの有無にかかわらず、落ちた後も開いた曲から見つかる。開いて保存せずに
    /// 閉じても、曲のファイルが要る間は残る。取り込みでなく、ほかに実体の無い Sampler の出力で見る。
    #[test]
    fn media_that_never_reached_the_bundle_survives_a_crash() {
        for with_autosave in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let dirs = AppDirs::under(tmp.path().join("appdata"));
            let mut app = headless_app_with_data_root(dirs.root());
            let id = app.cur.song_doc.unsaved.id();
            let dest = app.media_dest(MediaPool::Samples, "Sampler").unwrap();
            let captured = crate::handler::sampler::materialize_capture("Sampler_x", &[[0.5, 0.5]; 4_800], 48_000, &dest).unwrap();
            let mut placement = app.begin_placement(ImportTrackTarget::NoHint, None);
            assert!(app.place_imported_audio(&mut placement, captured));
            let daw = tmp.path().join("p").join("p.daw");
            let blocker = touch(daw.with_file_name("samples"));
            save(&mut app, &daw);
            if with_autosave {
                app.write_autosave();
                crate::autosave_writer::writer().wait_idle();
            }
            drop(app);
            std::fs::remove_file(blocker).unwrap();

            let mut app = reopen(&dirs, &daw);
            assert_audio_is_there(&app, daw.parent().unwrap());
            let key = app.cur.key;
            app.close_tab_now(key);
            drop(app);

            let mut app = reopen(&dirs, &daw);
            assert_audio_is_there(&app, daw.parent().unwrap());
            assert_eq!(app.cur.song_doc.unsaved.id(), id, "置き場を引き継ぐ");
            assert_saving_settles(&mut app, &dirs, id, &daw);
        }
    }

    /// 運べなかった曲を別のフォルダへ Save As しても、元の曲と控えの素材は置き場に残る。
    #[test]
    fn save_as_elsewhere_keeps_what_the_original_file_still_needs() {
        let (tmp, dirs, mut app, in_place) = imported();
        let id = app.cur.song_doc.unsaved.id();
        let daw = tmp.path().join("a").join("p.daw");
        let blocker = touch(daw.with_file_name("samples"));
        save(&mut app, &daw);
        let moved = tmp.path().join("b").join("p.daw");
        save(&mut app, &moved);
        assert_audio_is_there(&app, moved.parent().unwrap());
        assert!(!app.cur.song_doc.is_dirty() && in_place.exists());
        drop(app);
        std::fs::remove_file(blocker).unwrap();

        let mut app = reopen(&dirs, &daw);
        assert_audio_is_there(&app, daw.parent().unwrap());
        assert_saving_settles(&mut app, &dirs, id, &daw);
    }

    /// `track_ids` を録り始め、WAV が書かれている途中にする。戻り値は (トラック, 書き先)。
    fn start_take(app: &mut AppData, track_ids: &[u32]) -> Vec<(u32, PathBuf)> {
        let mut tracks = Vec::new();
        for &track_id in track_ids {
            let name = format!("t{track_id}");
            let (file, source_path) = app.reserve_take_path(&name).unwrap();
            write_wav(&file);
            tracks.push(PendingTakeTrack { track_id, file, source_path, channels: 1, pitch_semitones: 0.0, known_frames: 0, failed: false });
        }
        let files = tracks.iter().map(|t| (t.track_id, t.file.clone())).collect();
        app.cur.recording.audio_takes.push(PendingAudioTake {
            take_id: 1,
            tracks,
            sample_rate: 48_000,
            segments: Vec::new(),
            wait_until: None,
        });
        files
    }

    fn finish_take(app: &mut AppData, files: Vec<(u32, PathBuf)>, frames: u64) {
        let take = |(track_id, path)| AudioTakeResult { track_id, path, frames, dropped_frames: 0, error: None };
        app.handle_audio_takes_finished(AudioTakesFinished {
            take_id: 1,
            sample_rate: 48_000,
            segments: vec![AudioTakeSegment { start_beat: 8.0, file_frame: 0 }],
            segments_dropped: 0,
            takes: files.into_iter().map(take).collect(),
        });
    }

    /// 録音の最中に保存しても、録っているファイルは消えず、録り終えたらクリップになる。録音中に別のフォルダへ
    /// Save As しても同じ。
    #[test]
    fn saving_while_recording_keeps_the_take() {
        for saves in [&["a"][..], &["a", "a"], &["a", "b"]] {
            for saved_first in [false, true] {
                let (tmp, dirs, mut app, _) = imported();
                let id = app.cur.song_doc.unsaved.id();
                let daw = |dir: &str| tmp.path().join(dir).join("p.daw");
                if saved_first {
                    save(&mut app, &daw("a"));
                }
                let track_id = app.cur.song_doc.song().tracks[0].id;
                let files = start_take(&mut app, &[track_id]);
                for dir in saves {
                    save(&mut app, &daw(dir));
                }
                assert!(files[0].1.exists(), "録っている間に消えた ({saves:?} {saved_first})");
                finish_take(&mut app, files, 4_800);
                let last = daw(saves.last().unwrap());
                assert_eq!(app.cur.song_doc.song().media.audio_sources.len(), 2, "{}", app.ui_ephemeral.status_message);
                assert_audio_is_there(&app, last.parent().unwrap());
                assert_saving_settles(&mut app, &dirs, id, &last);
            }
        }
    }

    /// 録音中の Save As の後、新しいフォルダへ移せなかった WAV は、元の場所のファイルを指すクリップになる。残りの
    /// トラックは普通にクリップになる。
    #[test]
    fn a_take_that_cannot_follow_the_save_as_is_used_where_it_is() {
        let (tmp, _, mut app, _) = imported();
        app.edit_song(|song| song.tracks.push(common::model::Track { id: u32::MAX, clips: Vec::new(), ..song.tracks[0].clone() }));
        let daw = |dir: &str| tmp.path().join(dir).join("p.daw");
        save(&mut app, &daw("a"));
        let tracks: Vec<u32> = app.cur.song_doc.song().tracks.iter().map(|t| t.id).collect();
        assert_eq!(tracks.len(), 2);
        let before = app.cur.song_doc.song().media.audio_sources.len();
        let files = start_take(&mut app, &tracks);
        save(&mut app, &daw("b"));
        let stuck = files[0].1.clone();
        let dest = app.cur.recording.audio_takes[0].tracks[0].source_path.resolve(Some(&tmp.path().join("b"))).unwrap();
        std::fs::create_dir_all(dest.join("x")).unwrap();
        finish_take(&mut app, files, 4_800);

        let sources = &app.cur.song_doc.song().media.audio_sources;
        assert_eq!(sources.len(), before + 2, "{}", app.ui_ephemeral.status_message);
        assert_eq!(sources.values().filter(|s| s.path == AudioSourcePath::Absolute(stuck.clone())).count(), 1);
        assert_audio_is_there(&app, &tmp.path().join("b"));
        assert!(app.ui_ephemeral.status_message.contains(stuck.to_str().unwrap()), "{}", app.ui_ephemeral.status_message);
    }

    /// 印を書けない (データの場所が一杯など) 間は、保存で運べなかった素材を、閉じても消さない。
    #[test]
    fn a_place_is_not_removed_while_its_mark_cannot_be_written() {
        let (tmp, dirs, mut app, in_place) = imported();
        let daw = tmp.path().join("p").join("p.daw");
        touch(daw.with_file_name("samples"));
        std::fs::create_dir(used_by_path_for(&dirs.recovery_dir(), app.cur.song_doc.unsaved.id())).unwrap();
        save(&mut app, &daw);
        let key = app.cur.key;
        app.close_tab_now(key);
        assert!(in_place.exists());
    }

    /// 起動時の掃除は、印の付いた曲が要らないと確かめられた置き場だけを消す: 別の daw_gui が使っている / 曲のファイルが
    /// 見つからない / 読めない / 別の曲に替わっているものは残す。
    #[test]
    fn startup_sweep_keeps_marked_places_it_cannot_rule_out() {
        let (tmp, dirs, mut app, in_use) = imported();
        let saved = tmp.path().join("p").join("p.daw");
        touch(saved.with_file_name("samples"));
        save(&mut app, &saved);
        let good = tmp.path().join("good.daw");
        common::project::save_project(&good, &common::model::Song { project_id: 7, ..Default::default() }, None).unwrap();
        let marked = |daw: PathBuf, project_id: u64| {
            let mut place = UnsavedPlace::adopt(&dirs, DocId::new()).unwrap();
            assert!(place.mark(&dirs, Mark { project_id, daw }).unwrap());
            (touch(MediaPool::Bounce.unsaved_dir(&dirs, place.id()).join("a.wav")), place.id())
        };
        let project_id = common::project::load_project(&good).unwrap().song.project_id;
        let (unneeded, unneeded_id) = marked(good.clone(), project_id);
        let (unnumbered, _) = marked(good.clone(), 0);
        let (replaced, _) = marked(good, project_id ^ 1);
        let (missing, _) = marked(tmp.path().join("unplugged").join("x.daw"), 1);
        let (broken, _) = marked(touch(tmp.path().join("broken.daw")), 1);

        let _second = headless_app_with_data_root(dirs.root());
        assert!(!unneeded.exists() && !place_exists(&dirs, unneeded_id) && !unnumbered.exists());
        assert!(missing.exists() && broken.exists() && replaced.exists() && in_use.exists());
        assert_audio_is_there(&app, saved.parent().unwrap());
    }

    #[test]
    fn discarding_a_recovery_removes_its_place() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("tom.wav");
        write_wav(&wav);
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let (id, imported, autosave) = crashed_unsaved_doc(&dirs, &wav);

        let mut app = headless_app_with_data_root(dirs.root());
        app.discard_recovery(autosave.clone());
        assert!(!autosave.exists() && !imported.exists() && !place_exists(&dirs, id));
    }

    /// 起動時の掃除: 持ち主の記録 (recovery ファイル / 別プロセスのロック) が無い置き場だけを消す。
    /// 文書ごとに分ける前の版が直下に置いたファイルと、id の形でないフォルダには触らない。
    #[test]
    fn startup_sweep_removes_only_places_without_an_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let recovery = dirs.recovery_dir();
        let orphan = DocId::new();
        let orphan_files = [
            touch(MediaPool::Samples.unsaved_dir(&dirs, orphan).join("a.wav")),
            touch(MediaPool::Bounce.unsaved_dir(&dirs, orphan).join("b.wav")),
            touch(lock_path_for(&recovery, orphan)),
            touch(lock_path_for(&recovery, DocId::new())),
        ];
        let recovered = DocId::new();
        touch(recovery_path_for(&recovery, recovered));
        let busy = DocId::new();
        let kept = [
            touch(MediaPool::Samples.unsaved_dir(&dirs, recovered).join("c.wav")),
            touch(MediaPool::Bounce.unsaved_dir(&dirs, busy).join("d.wav")),
            touch(dirs.import_cache_dir().join("legacy_12345678.wav")),
            touch(dirs.import_cache_dir().join("notes").join("e.wav")),
        ];
        let _other_process = UnsavedPlace::adopt(&dirs, busy).unwrap();

        let _app = headless_app_with_data_root(dirs.root());

        for p in &orphan_files {
            assert!(!p.exists(), "orphan left: {}", p.display());
        }
        assert!(!place_exists(&dirs, orphan));
        for p in &kept {
            assert!(p.exists(), "owned / legacy removed: {}", p.display());
        }
    }
}
