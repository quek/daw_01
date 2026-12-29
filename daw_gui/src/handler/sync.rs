//! handler::sync — host sync (pull 型 LoadSong) + ARA document/region 同期 + port 解決
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use std::path::{Path, PathBuf};
use common::plugin_db::PluginDatabase;
use common::protocol::{AudioCommand, PluginCommand, ProjectKey};

impl AppData {
    // -------- IPC -----------------------------------------------------------

    pub(crate) fn send_audio(&self, msg: AudioCommand) {
        // r.md #16: 全文 Debug dump を info で吐くとログが肥大する (特に LoadSong は
        // 全 song を 1 行に serialize し、 ドラッグ中は毎 frame 送られる)。 debug へ
        // 降格し、 LoadSong は track/clip 数の要約だけにする (payload は落とす)。
        match &msg {
            // field の式は debug が有効なときだけ評価される (ドラッグ中の毎 frame に数えない)。
            AudioCommand::LoadSong { song, .. } => tracing::debug!(
                tracks = song.tracks.len(),
                clips = song.tracks.iter().map(|t| t.clips.len()).sum::<usize>(),
                "sending LoadSong to audio"
            ),
            other => tracing::debug!(msg = ?other, "sending to audio"),
        }
        let Some(tx) = self.ipc.audio_tx.as_ref() else {
            tracing::warn!("audio sender is not configured");
            return;
        };
        if let Err(e) = tx.send(msg) {
            self.log_send_failure("audio", &e);
        }
    }

    /// 子プロセスへの送信が失敗した (= 送り先の pipe loop が終わっている)。終了処理中は子を先に畳むので
    /// 起きて当たり前 (frame ごとの同期などは event の遮断を通らずに送る) — error にしない。
    fn log_send_failure(&self, child: &str, error: &dyn std::fmt::Display) {
        if self.shutdown.is_shutting_down() {
            tracing::debug!(child, %error, "command dropped: child already shut down");
        } else {
            tracing::error!(child, %error, "failed to enqueue command to child");
        }
    }

    pub(crate) fn send_plugin(&self, msg: PluginCommand) {
        // r.md #16: 全文 Debug dump は debug 降格 (info の既定ログには載せない)。
        tracing::debug!(msg = ?msg, "sending to plugin_host");
        let Some(tx) = self.ipc.plugin_tx.as_ref() else {
            tracing::warn!("plugin sender is not configured");
            return;
        };
        if let Err(e) = tx.send(msg) {
            self.log_send_failure("plugin_host", &e);
        }
    }

    /// 子プロセス sync の唯一の口 (docs/plan_arch_refactor.md §7.5 「sync 一本化」)。
    /// `edit_epoch` が前回 sync から進んでいるときだけ 6 段 choreography を実行し、
    /// 末尾で `last_synced_epoch` を現 epoch に更新する (choreography 内の
    /// `resolve_default_device_ports` normalize bump も吸収 = 1 frame で収束)。
    /// runner が frame 末に 1 回呼んで 1 frame 内の複数編集を 1 LoadSong に coalesce
    /// するほか、 編集直後に engine の最新 song 前提でコマンドを送る経路
    /// (Play / Seek / Export / PrepareVocalSynth 等) が送信直前に呼んで最新を先に
    /// 届ける (ensure-synced)。 epoch 一致時は即 return の no-op なので毎 frame・
    /// 毎コマンド前に呼んで安全。 旧 `sync_song_to_plugin_host` (無条件実行) +
    /// `flush_pending_host_sync` (`pending_host_sync` flag 経路) を吸収一本化した。
    /// `pub`: runner (frame flush) と各 handler (ensure-synced) のほか、 headless
    /// 統合テストが frame 境界を模して呼ぶ (`tests/app_state/*`)。
    ///
    /// r.md #131: 読み込み中の device の表 ([`Self::sync_loading_devices`]) もここで揃える — 増える分は `LoadSong` の
    /// 前、減る分は後。構造が変わらない frame でも表だけは揃える (読み込みの確定は Song を変えない)。
    pub fn flush_song_sync(&mut self) {
        let takes_changed = self.cell_takes_need_sync();
        if self.cur.song_doc.sync_epoch() == self.cur.pipc.last_synced_epoch {
            if takes_changed {
                // 曲は同じで、録っているセルの中身だけが増えた。
                self.send_song();
            }
            self.sync_loading_devices(false);
            return;
        }
        // v23 (review fix #4/#5/#6): daw_audio は各 device の役割を `ports` から
        // 位置導出する。旧 v22 project は load 直後 ports が default(全 false) で、
        // LoadSong 前に DB から解決しておかないと全 device が Inactive になり
        // 楽器が無音 / group FX が bypass される。picker 追加や SlotPluginLoaded で
        // 既に解決済みの device は ports != default なので skip され、steady state
        // では bool 比較だけで安い。この単一 chokepoint で全 load 経路を保護する。
        self.resolve_default_device_ports();
        self.join_split_mouths();
        // PR6: project_dir も送る (audio engine は AudioSourcePath::
        // ProjectRelative を解決するために必要、 §9.2)。 send_audio は
        // 順序保証付きの IPC なので SetProjectDir → LoadSong の順で
        // 送れば audio side の LoadSong handler 内で project_dir が
        // 既に最新になっている。
        let project_dir: Option<PathBuf> = self
            .cur.song_doc.file_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        self.send_audio(AudioCommand::SetProjectDir { project: self.pk(), dir: project_dir });
        // マスター音量は engine 側では atomic (`EngineShared.master_gain`) が live
        // 値を持つので、**送る Song から導いて**必ず一緒に届ける。ここは
        // 「Song が差し替わる」全経路 (Open / New / Undo / Redo / 復旧) が通る
        // 唯一の口なので、開いた直後に保存値が効かない取りこぼしが構造的に無い。
        self.send_audio(AudioCommand::SetMasterGain { project: self.pk(), gain: self.cur.song_doc.song().master_gain });
        self.sync_loading_devices(true);
        self.cur.pipc.sent_live_tracks = live_tracks(self.cur.song_doc.song());
        self.send_song();
        self.sync_loading_devices(false);
        self.sync_wired_inputs();
        // PR-V3: vocal track が builtin VOICEVOX を instrument に持つ場合、
        // notes / bpm 変更を plugin に flush して背景 synth を trigger。
        // 既存 vocal block (= track.instrument is None の旧 project) には
        // 影響しない (= sync_vocal_metadata 内で format check で skip)。
        self.sync_vocal_metadata();
        self.ask_readings_of_new_vocals();
        // (r.md #5 ARA2) ARA device を持つトラックの audio クリップを ARA document
        // として plugin host に公開する (差分があるときだけ送信)。
        self.sync_ara_documents();
        // 口パク自動再生成 (binding 済み vocal track のみ、debounce 付き)。
        self.mark_lipsync_dirty();
        // choreography 完了。 現 epoch を synced ベースラインにする
        // (resolve_default_device_ports の normalize bump も含めて吸収する
        // ため末尾で読む = 次 frame で epoch 一致 → no-op に収束)。
        self.cur.pipc.last_synced_epoch = self.cur.song_doc.sync_epoch();
    }

    /// いまの曲を engine へ送る。録音中のセルは曲に無いので、仮のセルとして足す (`docs/plan_session_cell_recording.md` §3.1)。
    /// 録音の実体は、それを指す仮のセルより先に届ける。
    fn send_song(&mut self) {
        self.announce_cell_takes();
        let mut song = self.cur.song_doc.song().clone();
        self.cur.recording.cell_takes.put_provisional_cells(&mut song);
        self.send_audio(AudioCommand::LoadSong { project: self.pk(), song });
    }

    /// r.md #131: engine が compile に使う「読み込み中の device」を `pending_plugin_loads` (所有者) のうちトラックを
    /// 止める分 ([`PendingLoad::holds_track`]) に揃える (前に送った集合と違うときだけ `SetLoadingDevices` を送る)。
    /// engine はこれを持つトラックをグラフに入れないので、有効に戻した / 開いた直後のトラックは読み込みが確定
    /// (成功 / 失敗) した瞬間から鳴る。まだ止めるか決めていない読み込みは、ここで置き場所を見て決める
    /// ([`Self::decide_load_holds`])。
    ///
    /// 順序が音を決める — engine は登録の無い device を素通しにするので:
    /// - **増える分は構造より前** (`grow_only = true`、前に送った集合 ∪ いまの読み込み中): `LoadSong` がトラックを
    ///   実行に入れる前に「読み込み中」を知っていないと、その間 FX の掛かっていない音が鳴る。
    /// - **減る分は構造より後** (`grow_only = false`): 消えた device (トラックの削除 / 無効化で読み込みを取り消した) を
    ///   それがまだ居る古い構造の上で外すと、一瞬素通しで鳴る。engine が今の構造を持っている (`LoadSong` の直後か、
    ///   送っていない編集が無い) ときだけ呼ぶ。読み込みが確定した 1 台は [`Self::settle_loading_device`]。
    pub(crate) fn sync_loading_devices(&mut self, grow_only: bool) {
        self.decide_load_holds();
        let pending = (self.cur.pipc.pending_plugin_loads.iter())
            .filter(|(_, load)| load.holds_track == Some(true))
            .map(|(&id, _)| id);
        let next: std::collections::BTreeSet<u64> = if grow_only {
            pending.chain(self.cur.pipc.last_sent_loading_devices.iter().copied()).collect()
        } else {
            pending.collect()
        };
        self.send_loading_devices(next);
    }

    /// まだ決めていない読み込み ([`PendingLoad::holds_track`] = `None`) が、確定までトラックを止めるかを決める。
    /// 呼ぶのは engine の構造がいまの Song に追いつく所 (`LoadSong` の直前か、送っていない編集が無いとき) だけなので、
    /// engine がいま鳴らしているもの ([`runs_in_engine`]) と Song (これから鳴らす置き場所) の比較になる:
    /// - 置き場所のトラックが鳴っている → その device がもうそこで鳴っていた (載せ直し) ときだけ止める。
    /// - 鳴っていない → 下の子のどれかが鳴っている (鳴っている子の上に group が戻った) なら止めない。それ以外は止める。
    ///
    /// Song に無い device (置く前 / 消えた) はどのトラックも止めない。
    fn decide_load_holds(&mut self) {
        let loads = &mut self.cur.pipc.pending_plugin_loads;
        if loads.values().all(|load| load.holds_track.is_some()) {
            return;
        }
        let song = self.cur.song_doc.song();
        let sent = &self.cur.pipc.sent_live_tracks;
        let holding: std::collections::HashSet<u64> = (self.cur.pipc.last_sent_loading_devices.iter().copied())
            .chain(loads.iter().filter(|(_, load)| load.holds_track == Some(true)).map(|(&id, _)| id))
            .collect();
        let runs = |track: u32| runs_in_engine(sent, &holding, track);
        for (&id, load) in loads.iter_mut().filter(|(_, load)| load.holds_track.is_none()) {
            load.holds_track = Some(match song.device_owner_track(id) {
                None => false,
                Some(track) if runs(track) => sent.get(&track).is_some_and(|t| t.devices.contains(&id)),
                Some(track) => !song.tracks.iter().any(|t| runs(t.id) && is_under(song, t, track)),
            });
        }
    }

    /// r.md #131: 読み込みが確定した (`SlotPluginLoaded` / `SlotPluginLoadFailed`) 1 台だけを engine の「読み込み中」から
    /// 外す。成功なら `OpenPluginShmem` を送った後に呼ぶ (登録より先に外すと、登録が届くまで素通しで鳴る)。失敗なら
    /// その device は素通しになる (失敗した device の規則)。ほかの差分 (まだ送っていない編集で消えた device) は
    /// 構造と一緒に [`Self::flush_song_sync`] が揃える — ここで外すと古い構造の上で素通しになる。
    pub(crate) fn settle_loading_device(&mut self, device_id: u64) {
        let mut next = self.cur.pipc.last_sent_loading_devices.clone();
        if next.remove(&device_id) {
            self.send_loading_devices(next);
        }
    }

    fn send_loading_devices(&mut self, next: std::collections::BTreeSet<u64>) {
        if next == self.cur.pipc.last_sent_loading_devices {
            return;
        }
        let device_ids = next.iter().copied().collect();
        self.send_audio(AudioCommand::SetLoadingDevices { project: self.pk(), device_ids });
        self.cur.pipc.last_sent_loading_devices = next;
    }

    /// (r.md #5 ARA2) Expose each ARA-capable device's track audio clips to the
    /// plug-in as an ARA document. Diffs against [`Self::ara_doc_cache`] so
    /// `SetupAraDocument` (which reinitialises the plug-in) is sent only when the
    /// resolved clip set changes, and `ClearAraDocument` for slots no longer ARA.
    pub(crate) fn sync_ara_documents(&mut self) {
        let Some(db) = self.ipc.plugin_db.clone() else {
            self.clear_all_ara_documents();
            return;
        };
        let project_dir: Option<PathBuf> = self
            .cur.song_doc.file_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let bpm = f64::from(self.cur.song_doc.song().bpm).max(1.0);

        // (v29 §2) ARA track が参照する in-memory (`Generated`) source を
        // 先に WAV へ materialize する (旧 `AraSourceSpec::Pcm` の置換)。
        // collect (下の &self ループ) が `ara_pcm_materialized` から path を
        // 引けるように、 &mut self が要るこの pre-pass で済ませる。
        self.materialize_generated_sources_for_ara(&db);

        // Resolve the current ARA clip set for every ARA device (v29:
        // 安定 device_id keyed)。
        let mut live: std::collections::HashMap<u64, Vec<common::protocol::AraClipSpec>> =
            std::collections::HashMap::new();
        // r.md #131: 無効トラックの ARA device は host に居ない (document を組まない。cache から外れた分は下の stale)。
        let song = self.cur.song_doc.song();
        for track in song.tracks.iter().filter(|t| song.track_effectively_enabled(t.id)) {
            for device in track.plugins() {
                if device.id == 0
                    || !db.find_by_id(&device.plugin_id).is_some_and(|entry| entry.is_ara())
                {
                    continue;
                }
                let clips = self.collect_ara_clips_for_track(track, project_dir.as_deref(), bpm);
                live.insert(device.id, clips);
            }
        }

        /// Two resolved ARA clip sets have the same graph (same regions on the same
        /// modifications and sources, in order) — only their placement / stretch
        /// may differ, so the device can be updated in place.
        fn ara_same_clip_set(
            a: &[common::protocol::AraClipSpec],
            b: &[common::protocol::AraClipSpec],
        ) -> bool {
            a.len() == b.len()
                && a.iter().zip(b).all(|(x, y)| {
                    x.region_key == y.region_key
                        && x.modification_id == y.modification_id
                        && x.source_id == y.source_id
                        && x.source_wav == y.source_wav
                })
        }
        fn ara_region_update_of(
            clip: &common::protocol::AraClipSpec,
        ) -> common::protocol::AraRegionUpdate {
            common::protocol::AraRegionUpdate {
                region_key: clip.region_key.clone(),
                placement: clip.placement,
            }
        }

        // Diff against the cache (before any &mut self send), splitting changes
        // into in-place region updates and full rebuilds. A device whose clip set
        // is unchanged but whose placement / stretch differs is updated via
        // `UpdateAraRegions` — `updatePlaybackRegionProperties` is safe while
        // rendering, so live tempo / edge-drag follow doesn't interrupt playback.
        // A device that is new or whose clip set changed is rebuilt.
        let mut rebuilds: Vec<(u64, Vec<common::protocol::AraClipSpec>)> = Vec::new();
        let mut updates: Vec<(u64, Vec<common::protocol::AraRegionUpdate>)> = Vec::new();
        for (key, clips) in &live {
            match self.cur.pipc.ara_doc_cache.get(key) {
                Some(prev) if prev == clips => {}
                Some(prev) if ara_same_clip_set(prev, clips) => {
                    updates.push((*key, clips.iter().map(ara_region_update_of).collect()));
                }
                _ => rebuilds.push((*key, clips.clone())),
            }
        }
        let stale: Vec<u64> = self
            .cur.pipc.ara_doc_cache
            .keys()
            .filter(|key| !live.contains_key(*key))
            .copied()
            .collect();

        let dormant = self.dormant_ara_archives(&rebuilds);
        self.cur.pipc.ara_doc_cache = live;
        for command in dormant {
            self.send_plugin(command);
        }
        for (device_id, clips) in rebuilds {
            // The saved ARA edits for this device: the host restores them only into
            // the objects this update creates (objects already in the document keep
            // their live edits), reading legacy persistent ids through the aliases.
            let (archive, archive_ids) = self
                .cur.song_doc
                .song()
                .plugin_by_id(device_id)
                .map(|d| (d.ara_archive.as_deref().map(<[u8]>::to_vec), d.ara_archive_ids.clone()))
                .unwrap_or_default();
            self.send_plugin(PluginCommand::SetupAraDocument {
                device: self.dev(device_id),
                clips,
                bpm,
                time_sig: (self.cur.song_doc.song().time_sig.0 as u16, self.cur.song_doc.song().time_sig.1 as u16),
                archive,
                archive_ids,
            });
        }
        for (device_id, regions) in updates {
            self.send_plugin(PluginCommand::UpdateAraRegions { device: self.dev(device_id), regions });
        }
        for device_id in stale {
            self.send_plugin(PluginCommand::ClearAraDocument { device: self.dev(device_id) });
        }
    }

    /// 組み直す document (`rebuilds`) に新しく現れる modification (自分の id と写した元) のうち、組み直す device の
    /// アーカイブに状態の無いものの、document の無い device の保存したアーカイブを預ける command
    /// ([`Self::dormant_ara_archive_commands`])。 `ara_doc_cache` を置き換える前に呼ぶ (前の同期で document に居た
    /// modification を見る)。
    fn dormant_ara_archives(&self, rebuilds: &[(u64, Vec<common::protocol::AraClipSpec>)]) -> Vec<PluginCommand> {
        let song = self.cur.song_doc.song();
        let mut out = Vec::new();
        for (device_id, clips) in rebuilds {
            let Some(target) = song.plugin_by_id(*device_id) else { continue };
            let known: std::collections::HashSet<&str> =
                self.cur.pipc.ara_doc_cache.get(device_id).into_iter().flatten().map(|c| c.modification_id.as_str()).collect();
            let fresh = clips.iter().filter(|c| !known.contains(c.modification_id.as_str()));
            let ids = fresh.flat_map(|c| {
                let own = std::iter::once((Some(self.pk()), c.modification_id.as_str()));
                own.chain(c.modification_origins.iter().map(|o| (o.project, o.modification_id.as_str())))
            });
            // 組み直す device のアーカイブにある状態は host がそこから戻す (ほかのアーカイブより先)。 別のタブの id は
            // このタブの目次と比べない。
            let wanted: Vec<(ProjectKey, &str)> = ids
                .filter_map(|(project, id)| project.map(|p| (p, id)))
                .filter(|&(p, id)| p != self.pk() || common::ara_ids::archived_id(&target.ara_archive_ids, id).is_none())
                .collect();
            for command in self.dormant_ara_archive_commands(&wanted, Some(&target.plugin_id)) {
                let device_of = |c: &PluginCommand| match c {
                    PluginCommand::KeepDormantAraArchive { device, .. } => Some(*device),
                    _ => None,
                };
                if !out.iter().any(|c| device_of(c) == device_of(&command)) {
                    out.push(command);
                }
            }
        }
        out
    }

    /// modification `wanted` (`(それが居るタブ, id)`) の状態を保存したアーカイブに持つ、plug-in host に document の無い
    /// device (無効のトラック / まだ document を送っていない) の、アーカイブを預ける command
    /// (`PluginCommand::KeepDormantAraArchive`、r.md #132 残件)。 無効のトラックから移す / 写すクリップの Melodyne の
    /// 編集はそのアーカイブにしか無い (有効なまま降ろした document は host が畳んだ時点の状態を持つ)。 `plugin_id` = 状態を
    /// restore する device の plug-in (クリップボードの写しは `None`)。
    pub(crate) fn dormant_ara_archive_commands(&self, wanted: &[(ProjectKey, &str)], plugin_id: Option<&str>) -> Vec<PluginCommand> {
        let tabs = std::iter::once(&self.cur).chain(&self.tabs.parked);
        let mut out = Vec::new();
        for tab in tabs.filter(|tab| wanted.iter().any(|(p, _)| *p == tab.key)) {
            let ids: Vec<&str> = wanted.iter().filter(|(p, _)| *p == tab.key).map(|(_, id)| *id).collect();
            let holders = tab.song_doc.song().all_plugins().filter(|d| {
                plugin_id.is_none_or(|p| d.plugin_id == p)
                    && !tab.pipc.ara_doc_cache.contains_key(&d.id)
                    && ids.iter().any(|id| common::ara_ids::archived_id(&d.ara_archive_ids, id).is_some())
            });
            out.extend(holders.filter_map(|d| {
                Some(PluginCommand::KeepDormantAraArchive {
                    device: common::protocol::DeviceAddr { project: tab.key, device_id: d.id },
                    plugin_id: d.plugin_id.clone(),
                    archive: d.ara_archive.as_deref()?.to_vec(),
                    archive_ids: d.ara_archive_ids.clone(),
                })
            }));
        }
        out
    }

    /// Send `ClearAraDocument` for every cached ARA device and empty the cache.
    pub(crate) fn clear_all_ara_documents(&mut self) {
        let stale: Vec<u64> = self.cur.pipc.ara_doc_cache.keys().copied().collect();
        self.cur.pipc.ara_doc_cache.clear();
        for device_id in stale {
            self.send_plugin(PluginCommand::ClearAraDocument { device: self.dev(device_id) });
        }
    }

    /// (v29 §2) 旧 `AraSourceSpec::Pcm` の置換: ARA device を持つ track の
    /// audio event が参照する `AudioSourcePath::Generated` (in-memory) source
    /// を、 app cache dir (`<app_dirs.root>/ara_pcm/ara_pcm_<hash>.wav`) へ
    /// interleaved f32 WAV として書き出し、 path を
    /// `ara_pcm_materialized` に登録する。 既に登録済み / ファイル既存なら
    /// no-op (Generated source は immutable)。 decoded buffer が GUI cache に
    /// 無い source は書けないので skip (= 従来どおり ARA に出さない)。
    ///
    /// 呼び出しは UI thread の song-sync 経路 (非 RT)。 1 source につき
    /// 1 回限りの書き出しなので同期で書く (bounce 済み in-memory audio が
    /// wire を渡って 16MB 上限を破る旧設計の置換、 `docs/plan_arch_refactor.md` §2)。
    pub(crate) fn materialize_generated_sources_for_ara(&mut self, db: &PluginDatabase) {
        use common::model::{AudioSourcePath, ClipContent};
        // 対象: ARA device を持つ track の audio event が参照する Generated source。
        let mut todo: Vec<common::model::AudioSourceId> = Vec::new();
        let song = self.cur.song_doc.song();
        for track in song.tracks.iter().filter(|t| song.track_effectively_enabled(t.id)) {
            let has_ara = track
                .plugins()
                .any(|d| db.find_by_id(&d.plugin_id).is_some_and(|e| e.is_ara()));
            if !has_ara {
                continue;
            }
            for clip in &track.clips {
                let Some(ClipContent::Audio(audio)) =
                    self.cur.song_doc.song().clip_contents.get(&clip.content_id)
                else {
                    continue;
                };
                for event in &audio.events {
                    let Some(source) = self.cur.song_doc.song().media.audio_sources.get(&event.source_id) else {
                        continue;
                    };
                    if matches!(source.path, AudioSourcePath::Generated { .. })
                        && !self.cur.pipc.ara_pcm_materialized.contains_key(&event.source_id)
                    {
                        todo.push(event.source_id);
                    }
                }
            }
        }
        todo.sort_unstable();
        todo.dedup();
        for source_id in todo {
            if let Err(e) = self.materialize_generated_source(source_id) {
                tracing::warn!(source_id, error = %e, "ARA: failed to materialize generated source");
            }
        }
    }

    /// 1 つの Generated source を WAV に書き出して `ara_pcm_materialized` に
    /// 登録する。 buffer 未 decode / app_dirs 無しは Err。
    pub(crate) fn materialize_generated_source(
        &mut self,
        source_id: common::model::AudioSourceId,
    ) -> anyhow::Result<()> {
        use std::hash::Hasher as _;
        let Some(buffer) = self.cur.media.audio_source_cache.get(source_id) else {
            anyhow::bail!("generated source {source_id} has no decoded buffer in the GUI cache");
        };
        let Some(dirs) = self.ui_prefs.app_dirs.as_ref() else {
            anyhow::bail!("app data dir unavailable");
        };
        // content hash (FNV-1a 相当は std に無いので DefaultHasher で代用 —
        // ファイル名の安定性は「同 session 同 content で同名」 が要件)。
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hasher.write_u32(buffer.sample_rate);
        hasher.write_u16(buffer.channels);
        hasher.write_u64(buffer.frames);
        for plane in &buffer.samples {
            for &s in plane {
                hasher.write_u32(s.to_bits());
            }
        }
        let hash = hasher.finish();
        let dir = dirs.root().join("ara_pcm");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("ara_pcm_{hash:016x}.wav"));
        if !path.exists() {
            let spec = hound::WavSpec {
                channels: buffer.channels.max(1),
                sample_rate: buffer.sample_rate.max(1),
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            // 名前は内容 hash なので、既にあれば完成品として ARA プラグインへ渡る。書きかけを
            // 最終名に出さない — 途中で落ちると壊れた WAV が以後ずっと使われる
            // ([`common::atomic_file`])。
            let pending = common::atomic_file::PendingFile::new(&path);
            let mut writer = hound::WavWriter::create(pending.path(), spec)?;
            let frames = buffer.frames as usize;
            let channels = buffer.samples.len().max(1);
            for frame in 0..frames {
                for ch in 0..channels {
                    let s = buffer
                        .samples
                        .get(ch)
                        .and_then(|plane| plane.get(frame))
                        .copied()
                        .unwrap_or(0.0);
                    writer.write_sample(s)?;
                }
            }
            writer.finalize()?;
            pending.publish_new()?;
            tracing::info!(source_id, path = %path.display(), "ARA: materialized generated source to WAV");
        }
        self.cur.pipc.ara_pcm_materialized.insert(source_id, path);
        Ok(())
    }

    /// (r.md #5 ARA2) Resolve a track's audio clips into ARA clip specs: one
    /// playback region per **piece shown in a clip's window** (r.md #132 残件 —
    /// an event hidden outside the window is not heard, and the window's edges
    /// crop the region), on the audio modification of its content and take and
    /// the audio source of its file (`common::ara_ids`), with the takes it was
    /// copied from (`AudioEvent::take_origins`, resolved to the tab they live in).
    /// Times convert from beats to seconds (ARA playback time is in seconds, on the same
    /// tempo-integrated clock the engine hands to plug-ins). File
    /// sources resolve to an absolute path; `Generated` resolves to its materialized WAV.
    pub(crate) fn collect_ara_clips_for_track(
        &self,
        track: &common::model::Track,
        project_dir: Option<&Path>,
        bpm: f64,
    ) -> Vec<common::protocol::AraClipSpec> {
        use common::model::ClipContent;
        let song = self.cur.song_doc.song();
        let tempo = std::cell::OnceCell::new();
        let tempo = &|| tempo.get_or_init(|| common::tempo_map::TempoMap::from_song(song));
        let mut out = Vec::new();
        for clip in &track.clips {
            let Some(ClipContent::Audio(audio)) = song.clip_contents.get(&clip.content_id) else {
                continue;
            };
            let (lo, hi) = clip.content_window();
            for i in common::model::shown_indices(&audio.events, (lo, hi)) {
                let event = &audio.events[i];
                let Some((source_wav, sample_rate)) = self.ara_source_wav(event.source_id, project_dir) else {
                    continue;
                };
                let (start, end) = (event.event_start_in_clip_beats, event.event_start_in_clip_beats + event.event_length_beats);
                let piece = common::model::event_piece(event, start.max(lo), end.min(hi));
                out.push(common::protocol::AraClipSpec {
                    source_wav,
                    source_id: common::ara_ids::source_id(event.source_id),
                    modification_id: common::ara_ids::modification_id(clip.content_id, event),
                    modification_origins: event.take_origins.iter().map(|o| self.ara_origin(o)).collect(),
                    region_key: common::ara_ids::region_key(clip.id, event.id),
                    placement: ara_region_placement(clip, &piece, sample_rate, bpm, tempo),
                });
            }
        }
        out
    }

    /// 写した元の take `origin` を plug-in host が引ける形にする: 元のプロジェクトが開いているタブ (いまのタブを先に)。
    fn ara_origin(&self, origin: &common::model::TakeOrigin) -> common::protocol::AraModificationOrigin {
        let here = self.cur.song_doc.song().project_id == origin.project_id;
        let project = if here {
            Some(self.pk())
        } else {
            self.tabs.parked.iter().find(|p| p.song_doc.song().project_id == origin.project_id).map(|p| p.key)
        };
        common::protocol::AraModificationOrigin {
            project,
            project_id: origin.project_id,
            modification_id: common::ara_ids::origin_modification_id(origin),
        }
    }

    /// ARA に渡す素材 `source_id` の絶対 WAV path と sample rate。 解決できなければ `None`。
    fn ara_source_wav(
        &self,
        source_id: common::model::AudioSourceId,
        project_dir: Option<&Path>,
    ) -> Option<(PathBuf, f64)> {
        use common::model::AudioSourcePath;
        let source = self.cur.song_doc.song().media.audio_sources.get(&source_id)?;
        let path = match &source.path {
            // (v29 §2) in-memory audio は wire に載せず、 事前に
            // `materialize_generated_sources_for_ara` が書き出した
            // WAV path を渡す (未 materialize = decoded buffer 無し
            // は従来どおり skip)。
            AudioSourcePath::Generated { .. } => self.cur.pipc.ara_pcm_materialized.get(&source_id)?.clone(),
            path => path.resolve(project_dir)?,
        };
        Some((path, f64::from(source.sample_rate).max(1.0)))
    }

    /// v23 (review fix): `ports` が未解決 (全 false) の device を plugin DB
    /// から解決する。旧 project load 直後の device は ports を持たないため、
    /// LoadSong 前にこれを呼ばないと daw_audio の役割導出が全 Inactive になり
    /// 無音になる。解決の規則は [`PortConfig::resolve`] が SSoT で、
    /// `SlotPluginLoaded` の backfill (`handler/devices.rs`) と同じものを使う。
    pub(crate) fn resolve_default_device_ports(&mut self) {
        let Some(db) = self.ipc.plugin_db.clone() else {
            return;
        };
        // 先に読みだけで解決の要否を判定する (steady state では bool 比較のみ)。
        // 解決は「ユーザー編集」ではない正規化なので normalize (undo 履歴に
        // 入れない。 epoch は進む = 子プロセス sync は走り、 2 周目は
        // 解決済みで no-op に収束する)。
        let needs = {
            let song = self.cur.song_doc.song();
            song.all_plugins()
                .any(|d| d.ports.is_unresolved() && db.find_by_id(&d.plugin_id).is_some())
        };
        if !needs {
            return;
        }
        // r.md #9: no-op 検出付き normalize。 解決が実際に ports を書き換えたとき
        // だけ epoch を bump する (既に解決済み / 解決結果が同じなら dirty 化
        // しない)。 旧 project の port 解決は本当に内容が変わる migration なので、
        // そのときは dirty で正しい (= 再保存で解決済み ports を永続化)。
        self.normalize_song_checked(|song| {
            let mut changed = false;
            song.for_each_plugin_mut(&mut |d| {
                let resolved = common::port_config::PortConfig::resolve(
                    d.ports,
                    db.find_by_id(&d.plugin_id).map(port_config_of),
                );
                if resolved != d.ports {
                    d.ports = resolved;
                    changed = true;
                }
            });
            changed
        });
    }

}

/// r.md #131: `song` で実行系に居るトラック (master を含む) の写し ([`ProjectIpc::sent_live_tracks`])。
fn live_tracks(song: &common::model::Song) -> std::collections::HashMap<u32, SentTrack> {
    let master = SentTrack { devices: common::model::plugins(&song.master_fx_chain).map(|p| p.id).collect(), parent: None };
    (song.tracks.iter().zip(song.effectively_enabled_mask()))
        .filter(|&(_, on)| on)
        .map(|(t, _)| (t.id, SentTrack { devices: t.plugins().map(|p| p.id).collect(), parent: t.parent_group_id }))
        .chain(std::iter::once((common::model::MASTER_TRACK_ID, master)))
        .collect()
}

/// r.md #131: engine がいま `track` を実行しているか — 最後に送った構造に居て、自分と祖先 group が止める device
/// (`holding`) を持たない (engine の `Song::executable_mask` と同じ規則を、送った構造の写しで引く)。
fn runs_in_engine(
    sent: &std::collections::HashMap<u32, SentTrack>,
    holding: &std::collections::HashSet<u64>,
    track: u32,
) -> bool {
    let mut cur = Some(track);
    // 祖先は高々トラック数 (それより深いなら親子が輪になっている — 送った構造では起きない)。
    for _ in 0..=sent.len() {
        let Some(id) = cur else { return true };
        let Some(t) = sent.get(&id) else { return false };
        if !t.devices.is_disjoint(holding) {
            return false;
        }
        cur = t.parent;
    }
    false
}

/// `song` で `t` が `group` の子孫か (親 group を辿る)。
fn is_under(song: &common::model::Song, t: &common::model::Track, group: u32) -> bool {
    let mut parent = t.parent_group_id;
    for _ in 0..song.tracks.len() {
        match parent {
            Some(p) if p == group => return true,
            Some(p) => parent = song.track_by_id(p).and_then(|g| g.parent_group_id),
            None => return false,
        }
    }
    false
}

/// (r.md #5 ARA2) audio event 1 つの ARA region の置き方 (秒)。
///
/// 見せるのは event の **窓** (r.md #132 残件: 分割の片は take の一部): modification の範囲は take の
/// 写像で窓に当たる source の区間、playback は窓の song 位置と長さ。 Raw は source を native rate で
/// そのまま鳴らす (playback 長 = modification 長、窓の長さで打ち切る)。 それ以外の mode は take の伸縮率で
/// 窓の source 区間を窓の拍の長さへ time-stretch する (手の端 drag / テンポ変更も同じ式に流れる。 #6 と対)。
/// ただし元の速さで鳴っている間 (engine が音に手を加えない間) は Raw と同じに置く。
/// 時刻は、plug-in に渡す時刻 (`ProcessData::song_pos_samples`) と同じ、テンポを積分した曲の頭からの秒。
fn ara_region_placement<'t>(
    clip: &common::model::Clip,
    event: &common::model::AudioEvent,
    sample_rate: f64,
    bpm: f64,
    tempo: &dyn Fn() -> &'t common::tempo_map::TempoMap,
) -> common::protocol::AraRegionPlacement {
    let window_start = event.source_start_frames as f64 / sample_rate;
    let time_stretch = event.stretch_mode != common::model::StretchMode::Raw
        && !(event.stretch_mode == common::model::StretchMode::Stretch
            && is_at_original_speed(clip, event, sample_rate, tempo));
    let song_secs = |beat: f64| tempo().beat_to_seconds(beat);
    let start_beat = clip.content_to_song_beat(event.event_start_in_clip_beats);
    let start_secs = song_secs(start_beat);
    let shown_secs = song_secs(start_beat + event.event_length_beats) - start_secs;
    // 見えている頭が読む素材 (source 窓の頭から) と、窓の先に残る素材と、1 秒に進む素材 (どれも秒)。
    let window = event.source_window_frames() as f64 / sample_rate;
    let (head, speed) = if time_stretch {
        let secs_per_take_beat = event.take_frames_per_beat(sample_rate * 60.0 / bpm) / sample_rate;
        (event.take_head_beats * secs_per_take_beat, event.event_length_beats * secs_per_take_beat / shown_secs.max(f64::EPSILON))
    } else {
        // 印のある音は印から、元の速さで読む音は見えている頭の素材 (錨) から。
        let by_markers = common::audio_render::warp_source_frame(event.take_head_beats, &event.beat_markers)
            .filter(|_| !event.reads_in_real_time())
            .map(|read| (read - event.source_start_frames as f64) / sample_rate);
        let head = by_markers.unwrap_or_else(|| {
            // ARA には移調を渡さないので、素材は元の速さで進む。take の頭から読む音は、割っても移調しても続きのまま。ほかの音は、
            // 見えている頭で鳴る素材から。
            let take = clip.content_to_song_beat(event.take_start_in_clip_beats());
            let secs = |a: f64, b: f64| song_secs(take + b) - song_secs(take + a);
            let natural = clip.raw_start(event, &|a, b| secs(a, b) * event.raw_rate(sample_rate as u32)) == 0.0;
            let start = if natural { 0.0 } else { clip.raw_start(event, &|a, b| secs(a, b) * sample_rate) };
            start / sample_rate + secs(0.0, event.take_head_beats)
        });
        (head, 1.0)
    };
    // 素材が見えている頭より後に始まるなら、その分だけ遅く置く。
    let late = (-head / speed).max(0.0);
    let head = head.max(0.0);
    let playback = (shown_secs - late).min((window - head) / speed).max(0.0);
    common::protocol::AraRegionPlacement {
        // r.md #44: event の song 位置は content 原点基準。
        start_in_playback_seconds: start_secs + late,
        duration_in_playback_seconds: playback,
        start_in_modification_seconds: window_start + head,
        duration_in_modification_seconds: playback * speed,
        time_stretch,
    }
}

/// 伸び縮みする `event` が、いまの曲のテンポでは元の速さで鳴っているか。
fn is_at_original_speed<'t>(
    clip: &common::model::Clip,
    event: &common::model::AudioEvent,
    sample_rate: f64,
    tempo: &dyn Fn() -> &'t common::tempo_map::TempoMap,
) -> bool {
    use common::model::natural_span::{marks_of, natural_shift};
    let start = clip.content_to_song_beat(event.event_start_in_clip_beats);
    let origin = clip.content_to_song_beat(event.take_start_in_clip_beats());
    let marks = marks_of(&event.beat_markers, (event.source_start_frames, event.source_end_frames), event.take_length_beats());
    let window = (start, start + event.event_length_beats);
    natural_shift(tempo(), &marks, origin, window, sample_rate as u32, event.source_start_frames).is_some()
}

#[cfg(test)]
mod ara_placement_tests {
    use super::ara_region_placement;
    use common::model::{AudioEvent, Clip, Song, StretchMode};

    /// テンポに付いて来るクリップも、元のテンポの間は伸縮しない region になり、テンポを変えると伸縮する。
    #[test]
    fn 元のテンポで鳴る_stretch_は伸縮しない_region_になる() {
        let event = AudioEvent {
            event_length_beats: 6.0,
            take_head_beats: 2.0,
            source_end_frames: 192_000,
            stretch_mode: StretchMode::Stretch,
            ..AudioEvent::default()
        };
        let clip = Clip { start_beat: 4.0, length_beats: 6.0, ..Clip::default() };
        let place = |mode, bpm: f64| {
            let song = Song { bpm: bpm as f32, ..Song::default() };
            let map = common::tempo_map::TempoMap::from_song(&song);
            ara_region_placement(&clip, &AudioEvent { stretch_mode: mode, ..event.clone() }, 48_000.0, bpm, &|| &map)
        };
        let natural = place(StretchMode::Stretch, 120.0);
        assert_eq!(natural, place(StretchMode::Raw, 120.0));
        assert_eq!((natural.time_stretch, natural.start_in_modification_seconds, natural.duration_in_modification_seconds), (false, 1.0, 3.0));
        // 拍の印でずらしてある音は、印の指す所から。
        let marked = |source_frame, locked_beat| common::model::BeatMarker { source_frame, locked_beat };
        let song = Song { bpm: 120.0, ..Song::default() };
        let map = common::tempo_map::TempoMap::from_song(&song);
        let shifted = AudioEvent { source_end_frames: 480_000, beat_markers: vec![marked(48_000, 0.0), marked(240_000, 8.0)], ..event.clone() };
        let shifted = ara_region_placement(&clip, &shifted, 48_000.0, 120.0, &|| &map);
        assert_eq!((shifted.time_stretch, shifted.start_in_modification_seconds, shifted.duration_in_modification_seconds), (false, 2.0, 3.0));
        let slower = place(StretchMode::Stretch, 90.0);
        assert!(slower.time_stretch);
        assert!((slower.duration_in_playback_seconds - 4.0).abs() < 1e-9 && (slower.duration_in_modification_seconds - 3.0).abs() < 1e-9);
    }

    /// 素材が見えている頭より後に始まる音 (錨・負の take の頭) の region は、鳴り始める所へ遅らせて置く。素材が先に終われば短い。
    #[test]
    fn 素材が窓の途中から始まる音は_その分だけ遅く置く() {
        let event = AudioEvent { id: 1, event_length_beats: 6.0, source_end_frames: 192_000, stretch_mode: StretchMode::Raw, ..AudioEvent::default() };
        let anchor = common::model::RawHead { event: 1, beat: 2.0, frame: 48_000.0, place: common::model::RawPlace::Unknown };
        let clip = Clip { start_beat: 4.0, length_beats: 6.0, raw_heads: vec![anchor], ..Clip::default() };
        let song = Song { bpm: 60.0, ..Song::default() };
        let map = common::tempo_map::TempoMap::from_song(&song);
        let place = |event: &AudioEvent| {
            let p = ara_region_placement(&clip, event, 48_000.0, 60.0, &|| &map);
            [p.start_in_playback_seconds, p.duration_in_playback_seconds, p.start_in_modification_seconds, p.duration_in_modification_seconds]
        };
        assert_eq!(place(&event), [5.0, 4.0, 0.0, 4.0]);
        // 1 拍後に始まり 2 拍早く終わる、2 倍の速さの take。
        let stretched = AudioEvent { stretch_mode: StretchMode::Repitch, take_head_beats: -1.0, take_tail_beats: -3.0, ..event };
        assert_eq!(place(&stretched), [5.0, 2.0, 0.0, 4.0]);
    }

    /// 割った片・頭を隠したクリップの region は、移調しても割っても、割って移調する順がどちらでも、同じ素材 (元の速さで 2 秒目) から。
    #[test]
    fn 移調した片の_region_も_見えている頭の素材から始まる() {
        use common::model::{AudioContent, AudioSource, AudioSourcePath, ClipContent, ClipKey, RawHeadsWatch, Track, shown_indices};
        let first = ClipKey { track_id: 1, clip_id: 1 };
        let start_song = || {
            let mut song = Song { bpm: 120.0, ..Song::default() };
            let path = AudioSourcePath::Absolute("/ara/a.wav".into());
            song.media.audio_sources.insert(1, AudioSource { path, sample_rate: 48_000, channels: 2, frames: 192_000, original_bpm: None, root_key: None });
            let event = AudioEvent { id: 1, source_id: 1, event_length_beats: 8.0, source_end_frames: 192_000, stretch_mode: StretchMode::Raw, ..AudioEvent::default() };
            let content_id = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new());
            let clip = Clip { id: 1, length_beats: 8.0, content_id, ..Clip::default() };
            song.tracks.push(Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Track::default() });
            song.settle_raw_heads(&mut RawHeadsWatch::default());
            song
        };
        for semitones in [-12.0_f32, 5.0, 12.0] {
            let pitch = |song: &mut Song, key: ClipKey| {
                let clip = song.clip_by_key(key).expect("クリップ");
                let shown = shown_indices(song.clip_contents[&clip.content_id].audio_events().expect("audio"), clip.content_window());
                song.remap_audio_events(&[(key, shown)], |_| true, |e| e.pitch_semitones = semitones);
                song.settle_raw_heads(&mut RawHeadsWatch::default());
            };
            for how in ["割って移調", "移調して割る", "頭を隠して移調"] {
                let mut song = start_song();
                if how == "移調して割る" {
                    pitch(&mut song, first);
                }
                let key = if how == "頭を隠して移調" {
                    song.trim_clip(first, |c| (c.start_beat, c.content_offset_beats, c.length_beats) = (4.0, 4.0, 4.0));
                    first
                } else {
                    song.split_clip(first, &[4.0])[1]
                };
                song.settle_raw_heads(&mut RawHeadsWatch::default());
                if how != "移調して割る" {
                    pitch(&mut song, key);
                }
                let clip = song.clip_by_key(key).expect("クリップ");
                let events = song.clip_contents[&clip.content_id].audio_events().expect("audio");
                let event = &events[shown_indices(events, clip.content_window())[0]];
                let map = common::tempo_map::TempoMap::from_song(&song);
                let region = ara_region_placement(clip, event, 48_000.0, 120.0, &|| &map);
                // 曲の拍 4 (2 秒) で鳴る、素材の秒。
                let at = region.start_in_modification_seconds + 2.0 - region.start_in_playback_seconds;
                assert!((at - 2.0).abs() < 1e-3 && region.duration_in_modification_seconds > 1.9, "{how} {semitones}: {region:?}");
            }
        }
    }
}
