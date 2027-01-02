//! handler::mixer — master gain / track volume/pan/send / mute-solo-arm / plugin db picker
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use crate::device_addr::InsertAt;
use crate::handler::project::SavedSlot;
use std::sync::{Arc};
use common::model::{InstrumentSource, MAX_TRACK_GAIN, SendMode, Song};
use common::protocol::AudioCommand;
use common::unreadable_plugin::UnreadablePlugin;
use daw_ui_core::DOUBLE_CLICK_INTERVAL;

fn send_mut(song: &mut Song, track_id: u32, send_id: u32) -> Option<&mut common::model::Send> {
    song.track_by_id_mut(track_id)?.sends.iter_mut().find(|s| s.id == send_id)
}

impl AppData {
    pub(crate) fn set_master_gain(&mut self, gain: f32) {
        // +6 dB (amp 2.0) までブースト可 — フェーダーの MeterScale 上端に一致
        // (r.md #11。 unity 上限だと 0dB より上げると即 0dB に戻っていた)。
        let clamped = gain.clamp(0.0, MAX_TRACK_GAIN);
        // マスター音量は **曲の一部** なので Song が SSoT (= 保存され、変えると
        // dirty が立つ)。`set_track_volume` と同じ形: 実際に変わったときだけ
        // epoch を bump し (drag 途中の crash でも autosave に乗る)、engine へは
        // 軽量 IPC で即座に届ける (LoadSong の同期待ちでフェーダーが遅れない)。
        let changed = self.edit_song_checked(|song| {
            let changed = (song.master_gain - clamped).abs() > f32::EPSILON;
            song.master_gain = clamped;
            changed
        });
        if changed {
            self.send_audio(AudioCommand::SetMasterGain { project: self.pk(), gain: clamped });
        }
    }

    // -------- Plugin picker -----------------------------------------------

    /// 単一デバイスチェーン (`docs/plan_linear_chain.md` §5): plugin を選ぶと、
    /// 役割を判定せず **チェーンの既定位置** (r.md #129 Q6: 組み込みの手前) に挿す。
    /// 役割は位置から導出されるので、降格 / 昇格 / セクション振り分けは不要
    /// (ユーザーが後で並び替える)。builtin VOICEVOX を挿したときだけ vocal track
    /// 化する特例 (`source = Vocal`) は維持する。
    pub(crate) fn select_plugin_from_db(&mut self, id: String, keep_open: bool, open_gui: bool) {
        // picker を開いた chain は **picker が開いている間だけ** の挿入先。閉じた後に同じ event で足す口
        // (picker の外から送るテスト / smoke test) が、前に picker を開いた chain へ挿さないようにする。
        // 宛先を決めて足す口は `DeviceEvent::AddPlugin` (インスペクタの「+ 字幕デバイス」)。
        let picker_target =
            if self.ui_ephemeral.is_plugin_picker_open { self.ui_ephemeral.plugin_picker_target } else { None };
        // 無修飾 / Shift は選択で閉じる。 Ctrl (keep_open) は開いたまま連続追加
        // できる。
        if !keep_open {
            self.ui_ephemeral.is_plugin_picker_open = false;
        }
        // 知らない id で挿す先 (トラックが 1 本も無ければ足すトラック) を作らない。
        if !self.is_addable_device_id(&id) {
            return;
        }
        let Some(dest) = self.plugin_insert_chain(picker_target) else { return };
        self.add_plugin_from_db(&id, dest, InsertAt::Default, open_gui);
    }

    /// `id` を足せるか: Parallel / 内蔵 device の picker id か、plugin DB にある id。
    pub(crate) fn is_addable_device_id(&self, id: &str) -> bool {
        if id == common::plugin_db::PARALLEL_PICKER_ID || common::model::NativeKind::from_picker_id(id).is_some() {
            return true;
        }
        let Some(db) = self.ipc.plugin_db.as_ref() else {
            tracing::warn!(id, "plugin_db not available");
            return false;
        };
        let found = db.find_by_id(id).is_some();
        if !found {
            tracing::error!(id, "picked plugin id not in database");
        }
        found
    }

    /// `DeviceEvent::AddPlugin` / picker の選択 / ブラウザ: `id` を chain `dest` の `at` (既定位置は r.md #129 Q6: 組み込みの
    /// 手前) に挿す。音源トラック化 / Transform の既定値 / 有効かどうかは、**挿す chain の持ち主** のトラックで決める。
    /// 戻り値 = 足した device の id。
    pub(crate) fn add_plugin_from_db(
        &mut self,
        id: &str,
        dest: common::model::ChainRef,
        at: InsertAt,
        open_gui: bool,
    ) -> Option<u64> {
        self.add_plugin_with_preset(id, dest, at, open_gui, None)
    }

    /// [`Self::add_plugin_from_db`]。`preset` = 載せるときに読み込ませる、プラグイン自身のプリセット。
    pub(crate) fn add_plugin_with_preset(
        &mut self,
        id: &str,
        dest: common::model::ChainRef,
        at: InsertAt,
        open_gui: bool,
        preset: Option<common::plugin_preset::PresetAddr>,
    ) -> Option<u64> {
        // r.md #110: 「Parallel」 は plugin ではなく container、 r.md #129 (Q8): 内蔵 4 種は daw_audio が
        // in-process で処理する device。 どちらも DB を引かない。内蔵は Shift なし (= GUI を開く) なら Par を開く。
        if let Some(kind) = common::model::NativeKind::from_picker_id(id) {
            return self.add_native(dest, kind, at, open_gui);
        }
        if id == common::plugin_db::PARALLEL_PICKER_ID {
            return self.add_parallel(dest, at);
        }
        let Some(db) = self.ipc.plugin_db.clone() else {
            tracing::warn!(id, "plugin_db not available");
            return None;
        };
        let Some(entry) = db.find_by_id(id) else {
            tracing::error!(id, "plugin id not in database");
            return None;
        };
        let entry_id = entry.id.clone();
        let entry_format = entry.format;
        // 役割導出の入力 (= ports)。append する device に持たせ、LoadSong で
        // daw_audio に運ぶ (= daw_audio が DB なしに役割を導出できる SSoT)。
        let ports = port_config_of(entry);
        let hybrid_instrument = crate::handler::devices::is_hybrid_instrument(entry, ports);
        let is_voicevox = entry_id.as_str() == common::plugin_db::BUILTIN_ID_VOICEVOX;
        // 音源トラック化 / Transform の既定値 / 有効かどうかは、cursor ではなく **挿す chain の持ち主** のトラックで
        // 決める (picker を別トラックの chain で開いていても、宛先を持つ `AddPlugin` でも取り違えない)。
        let owner = self.cur.song_doc.song().chain_owner_track(dest)?;

        // 内蔵映像効果は GUI 描画パスで処理する device。plugin_host に
        // load せず (load_builtin に該当無し)、モデルへ append するだけ。engine の
        // `process_track_owned` は `plugin_refs` (device_id → entry) に無い device を skip し
        // (= 音声バス素通り)、audio の出力は変わらない。param は GUI が automation/変調を
        // 評価して描画に使う。
        // v29: 新規 device の安定 id を Song allocator で採番する
        // (0 のまま送る/積むのは禁止 — id addressing の根)。
        let device_id = self.edit_song(|song| song.alloc_device_id())?;

        let is_video = ports.is_video();
        let sound = preset.map(|addr| Arc::new(common::plugin_preset::LoadedSound::new(addr)));
        // r.md #131: 無効なトラックへ足した plugin は Song に置くだけ (有効に戻したとき reconcile が載せる)。
        if !is_video && self.cur.song_doc.song().track_effectively_enabled(owner) {
            // ユーザーが手動追加した plugin は load 完了時に daw_audio 再 sync +
            // (open_gui なら) GUI 自動 open する (project-load の一斉復元はこの
            // 集合に積まれない)。 Shift (open_gui=false) でも sync は必要なので
            // 常に積み、 auto-open だけ値で分岐する。
            self.cur.pipc
                .pending_added_plugin_finalize
                .insert(device_id, open_gui);
            self.send_set_slot_plugin(device_id, &entry_id, (entry_format, ""), SavedSlot { sound: sound.clone(), ..SavedSlot::default() });
        }

        // マスターの映像効果は、挿しただけでは手元に出ない。見る手を知らせる。
        if crate::video_fx::shader_def(&entry.id).is_some()
            && owner == common::model::MASTER_TRACK_ID
            && !self.ui_ephemeral.screen_fx_view {
            let key = crate::view::shortcuts::shortcut_hint("daw.toggle_screen_fx_view").unwrap_or_default();
            self.ui_ephemeral.status_message = format!("画面の映像効果: 画面ごとの書き出しでかかります (手元でも見る: {key})");
        }

        let mut new_device = common::model::PluginInstance {
            id: device_id,
            hybrid_instrument,
            sound,
            ..common::model::PluginInstance::with_ports(entry_id, entry_format, ports)
        };
        // シードを持つ映像効果は、挿すたびに別の絵にする。
        if let Some(seed) = common::video_fx::def_by_id(&new_device.plugin_id).and_then(|def| def.seed_param()) {
            new_device.param_values.insert(seed.id, seed.kind.real_to_norm(crate::video_fx::random_seed(None)));
        }
        // 挿す位置は closure の中 (実行時の Song) で解決する。
        self.edit_song(move |song| {
            let added_transform = new_device.plugin_id == common::video_fx::TRANSFORM_ID;
            let at = at.resolve(song, dest).unwrap_or(0);
            song.insert_device(dest, at, common::model::Device::Plugin(new_device));
            // master (`master_fx_chain`) にはトラックとしての印が無い。
            let Some(track) = song.track_by_id_mut(owner) else { return };
            // Transform 配置 device を刺したら group_transform を有効化
            // (resolve_track_transform は device-gate + group_transform 値。未初期化なら
            // identity 配置で no-op になり、inspector で編集を始められない)。
            if added_transform && track.group_transform.is_none() {
                track.group_transform = Some(common::model::GroupTransform::default());
            }
            // builtin VOICEVOX を挿したら vocal track 化。 旧 "+Vocal Track"
            // ボタンの役割をここに集約。 歌詞 synth の gating 自体は
            // `Track::is_voicevox_vocal()` (= device の実在) が SSoT なので、
            // この marker が無くても device さえ在れば synth は走る。 marker は
            // legacy migration (`migrate_legacy_vocal_tracks`) の入力として残す。
            // それ以外の device を挿しても既存の vocal 状態は変えない。
            if is_voicevox {
                // 声は per-clip (`Clip::speaker_id`)。 トラックは
                // 「VOICEVOX で鳴らす」 印 (unit marker) のみ持つ。
                track.source = InstrumentSource::Vocal;
            }
        });
        Some(device_id)
    }

    /// picker で選んだ device を挿す chain。picker を開いた chain (まだ在れば) > cursor のトラック (master を含む)。
    ///
    /// どちらも無く、曲にトラックが 1 本も無ければ **トラックを足してそこへ挿す** (足したトラックが cursor になる)
    /// — 挿す先が無いのに選べた「追加」を、空のトラックだけ残して捨てない。足すのは device の追加と同じ event の中
    /// なので、トラックと device は 1 undo step。master 宛て (master の chain で picker を開いた / cursor が master) は
    /// そのまま master に挿し、トラックは足さない。
    pub(crate) fn plugin_insert_chain(&mut self, picker_target: Option<common::model::ChainRef>) -> Option<common::model::ChainRef> {
        let existing = self.existing_insert_chain(picker_target);
        if existing.is_some() || !self.cur.song_doc.song().tracks.is_empty() {
            return existing;
        }
        self.action_add_instrument_track().map(common::model::ChainRef::Track)
    }

    /// [`Self::plugin_insert_chain`] のうち、トラックを足さずに決まる分。
    fn existing_insert_chain(&self, picker_target: Option<common::model::ChainRef>) -> Option<common::model::ChainRef> {
        let song = self.cur.song_doc.song();
        let exists = |c: &common::model::ChainRef| song.chain_devices(*c).is_some();
        picker_target
            .filter(exists)
            .or_else(|| self.cursor_track_id().map(common::model::ChainRef::Track).filter(exists))
    }

    /// picker で選んだ device を挿せるか ([`Self::plugin_insert_chain`] が宛先を返すか)。挿せない picker は開かない。
    pub(crate) fn has_plugin_insert_target(&self, picker_target: Option<common::model::ChainRef>) -> bool {
        self.existing_insert_chain(picker_target).is_some() || self.cur.song_doc.song().tracks.is_empty()
    }

    // PR-V4: 旧 VOICEVOX synth path (begin_vocal_synth /
    // finish_vocal_synth) は削除。 vocal track は builtin VOICEVOX
    // instrument plugin で再生され、 歌詞 flush は sync_vocal_metadata で
    // 自動行われる (= explicit Synth ボタンは不要)。

    /// VOICEVOX engine を、 初めて要るようになったとき (歌声の合成 / 口パク / 歌詞の漢字の読み) に起こす。 background
    /// thread で `voicevox_engine::is_running()` を確認し、 未起動なら `engine_command` で localhost:50021 を
    /// 立ち上げる。 試すのは 1 度だけ (`voicevox_launch_attempted`) なので、 ユーザーが engine を落としたら、 起こし直すのも
    /// ユーザー。 child は daw_gui の job (`crate::job`) の中に起こすので、 daw_gui と一緒に止まる。
    pub(crate) fn ensure_voicevox_engine(&mut self) {
        if self.voicevox.voicevox_launch_attempted {
            return;
        }
        self.voicevox.voicevox_launch_attempted = true;
        let job = Arc::clone(&self.ipc.child_job);
        let slot = Arc::clone(&self.voicevox.spawned_engine);
        std::thread::spawn(move || {
            if crate::voicevox_engine::is_running() {
                return;
            }
            let Some(engine) = crate::voicevox_engine::resolve_engine_path() else {
                let cfg_hint = crate::voicevox_engine::engine_path_config_file()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "<no app data directory>".into());
                tracing::warn!(
                    hint = %cfg_hint,
                    "VOICEVOX engine path not configured (set DAW_VOICEVOX_PATH or write the engine path to the config file)"
                );
                return;
            };
            tracing::info!(?engine, "lazy spawn VOICEVOX engine for builtin plugin");
            // (r.md #61) handle を保持する。旧実装は `std::mem::forget`
            // で捨てており、停止手段が job を閉じることしか
            // 無かった (= 終了シーケンスが engine の停止を所有できない)。
            //
            // **slot を取ってから起こす**。`is_running()` の HTTP
            // タイムアウト (最大 1 秒) を待っている間に終了シーケンスが
            // 始まっていたら起こさない (job が閉じた後なら job 自身も断る)。
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutting_down {
                tracing::warn!("shutdown began before the VOICEVOX engine was spawned; not spawning it");
                return;
            }
            match job.spawn_std(crate::voicevox_engine::engine_command(&engine)) {
                Ok(child) => guard.child = Some(child),
                Err(e) => {
                    tracing::error!(error = ?e, ?engine, "failed to spawn VOICEVOX engine");
                }
            }
        });
        // engine が立ち上がる (or 既に起動中) のと並行して
        // /singers を取得し、 Clip Inspector の声 dropdown を埋める。
        self.spawn_fetch_singers();
        // (talk) /speakers (talk 声一覧) も取得し、 Text clip Inspector の talk 声
        // dropdown を埋める (`docs/plan_voicevox_talk.md` §4)。
        self.spawn_fetch_speakers();
    }

    // -------- Plugin DB rescan --------------------------------------------

    /// プラグインを探し直す。`retry_unreadable` = 前に読めなかったファイルが変わっていなくても、もう一度、長めに待って読む。
    pub(crate) fn begin_rescan(&mut self, retry_unreadable: bool) {
        if self.ipc.is_rescanning {
            return;
        }
        self.ipc.is_rescanning = true;
        let slot = Arc::clone(&self.ipc.rescan_result);
        let proxy = self.ipc.event_proxy.clone();
        let job = Arc::clone(&self.ipc.child_job);
        // 検証用の起動の走査は一部の場所しか見ないので、控えに書かない。
        let cache = (!crate::background_run::is_verification()).then(common::plugin_db::default_cache_path).flatten();
        let old = self.ipc.plugin_db.clone().unwrap_or_default();
        let known = old.unreadable().iter().filter(|u| !retry_unreadable && u.is_unchanged());
        let skip: Vec<std::path::PathBuf> = known.map(|u| u.path.clone()).collect();
        std::thread::spawn(move || match crate::subprocess::scan_plugins(&*job, &skip, retry_unreadable) {
            Some(mut db) => {
                db.inherit_unreadable(&old, &skip);
                // VST3 / CLAP とも descriptor からは port 構成が分からない
                // (VST3 は category tag 無し、 CLAP は feature に note 出力の有無が無い)。
                // 各プラグインを使い捨て probe プロセスで起動して note in/out・audio out
                // を読み、 PluginEntry の 3 bool (capability の SSoT) を更新する。 probe
                // 失敗 / timeout は scan-time 暫定値を保持 (退行しない)。 builtin は code が
                // SSoT なので probe しない。
                let probe_idx: Vec<usize> = db
                    .entries()
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| {
                        matches!(
                            e.format,
                            common::plugin_format::PluginFormat::Vst3
                                | common::plugin_format::PluginFormat::Clap
                        ) && !skip.contains(&e.path)
                    })
                    .map(|(i, _)| i)
                    .collect();
                let total = probe_idx.len();
                for (n, &i) in probe_idx.iter().enumerate() {
                    proxy.send(AppEvent::RescanProgress { done: n, total });
                    let (format, path, id) = {
                        let e = &db.entries()[i];
                        (e.format, e.path.clone(), e.id.clone())
                    };
                    if let Some(probe) =
                        crate::subprocess::probe_plugin_ports(format, &path, &id, &*job)
                    {
                        db.update_entry(i, |e| apply_probe(e, &probe));
                    }
                }
                if total > 0 {
                    proxy.send(AppEvent::RescanProgress { done: total, total });
                }
                // probe 済みを示す版を立てる (起動時の自動再 probe 判定用)。
                db.set_port_probe_version(common::plugin_db::PORT_PROBE_VERSION);
                if let Some(cache) = cache
                    && let Err(e) = db.save_to_file(&cache)
                {
                    tracing::warn!(
                        error = ?e,
                        path = %cache.display(),
                        "failed to persist rescanned plugin_db"
                    );
                }
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(db);
                }
                proxy.send(AppEvent::PluginDbRescanCompleted);
            }
            None => {
                tracing::warn!("plugin rescan subprocess failed; keeping current plugin DB");
                proxy.send(AppEvent::PluginDbRescanCompleted);
            }
        });
    }

    pub(crate) fn finish_rescan(&mut self) {
        self.ipc.is_rescanning = false;
        // 走査進捗 overlay を消す (Phase B)。
        self.cur.media.load_progress = None;
        let Some(new_db) = self.ipc.rescan_result.lock().ok().and_then(|mut g| g.take()) else {
            self.ui_ephemeral.status_message = "プラグインを探せませんでした (前の一覧のまま使います)".into();
            return;
        };
        if let Some(note) = unreadable_note(&new_db) {
            self.ui_ephemeral.status_message = note;
        }
        let new_db = match self.ipc.plugin_db.as_deref() {
            // 検証用の起動の走査は一部の場所しか見ないので、見なかった分は今の一覧のまま残す。
            Some(old) if crate::background_run::is_verification() => {
                let unseen = old.entries().iter().filter(|e| new_db.find_by_id(&e.id).is_none());
                let entries = new_db.entries().iter().chain(unseen).cloned().collect();
                let seen = |u: &UnreadablePlugin| new_db.is_unreadable(&u.path) || new_db.still_lists(u);
                let unread = new_db.unreadable().iter().chain(old.unreadable().iter().filter(|u| !seen(u))).cloned().collect();
                common::plugin_db::PluginDatabase::new(entries, None, common::plugin_db::PORT_PROBE_VERSION)
                    .with_unreadable(unread)
            }
            _ => new_db,
        };
        self.ipc.plugin_db = Some(Arc::new(new_db));
        self.rebuild_picker_entries();
        self.refresh_picker_visible();
        self.scan_plugin_presets();
        // (r.md #5 ARA2) A rescan can reclassify an already-loaded plug-in as
        // ARA-capable (e.g. a cache that predated ARA detection). Re-resolve ARA
        // documents so such a plug-in gets its `SetupAraDocument` now instead of
        // only on the next song edit.
        self.sync_ara_documents();
        for key in self.tabs.order.clone() {
            self.with_project(key, |app| {
                app.cur.pipc.hybrid_marks_due = true;
                app.resume_hybrid_marks();
            });
        }
    }

    /// 読み込み済みの plugin の `hybrid_instrument` を、走査し直した DB で決め直す (読み込みの確定時に決めた分は、前の
    /// DB の名乗りのまま)。オフライン描画の間は曲を変えられないので、終わった後にする (`handle_event` の一番外側の終わりでも呼ぶ)。
    pub(crate) fn resume_hybrid_marks(&mut self) {
        if !self.cur.pipc.hybrid_marks_due || self.offline_render_busy() {
            return;
        }
        self.cur.pipc.hybrid_marks_due = false;
        let Some(db) = self.ipc.plugin_db.clone() else { return };
        // 読み込むたびに決まる値なので、`*` は付けない。undo で古い値に戻らないよう、履歴の曲も直す。
        self.write_derived_song(|song| {
            let mut changed = false;
            song.for_each_plugin_mut(&mut |p| {
                if let Some(e) = db.find_by_id(&p.plugin_id) {
                    let hybrid = crate::handler::devices::is_hybrid_instrument(e, p.ports);
                    changed |= std::mem::replace(&mut p.hybrid_instrument, hybrid) != hybrid;
                }
            });
            changed
        });
    }

    // -------- Mixer --------------------------------------------------------

    // Phase 6 review (SSOT fix): `track_id` は stable な Track::id。 旧 GUI
    // 側は Vec index を受け取って `self.cur.song_doc.song().tracks.get_mut(idx)` していたが、
    // IPC を通すと audio engine 側の Vec 順序とずれて race を起こすため、
    // ここから IPC まで一貫して id で識別する。
    pub(crate) fn set_track_volume(&mut self, track_id: u32, volume: f32) {
        // +6 dB (amp 2.0) まで許可 — フェーダー / automation の range に一致
        // (r.md #11。 unity 上限だとフェーダーを 0dB より上げると 0dB へ戻った)。
        let v = volume.clamp(0.0, MAX_TRACK_GAIN);
        // 存在しない track は no-op (audio send / last-touched も出さない = 旧 early return)。
        if !self.cur.song_doc.song().tracks.iter().any(|t| t.id == track_id) {
            return;
        }
        // SetSongBpmFromScrub と同 idiom: 値が実際に変わったときだけ dirty を立てて
        // autosave に乗せる (= edit_song_checked が changed のときだけ epoch を bump、
        // drag 途中 crash でも保存)。
        let changed = self.edit_song_checked(|song| {
            let Some(t) = song.tracks.iter_mut().find(|t| t.id == track_id) else {
                return false;
            };
            let changed = (t.volume - v).abs() > f32::EPSILON;
            t.volume = v;
            changed
        });
        if changed {
            self.send_audio(AudioCommand::SetTrackVolume { project: self.pk(), track: track_id, volume: v });
        }
        // gui_01 #028 §7.3: knob 操作で last-touched param を更新。
        // `A` キー shortcut の source になる。
        let target = common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume);
        self.note_param_written(track_id, target, "Volume".to_string());
    }

    pub(crate) fn set_track_pan(&mut self, track_id: u32, pan: f32) {
        let p = pan.clamp(-1.0, 1.0);
        // 存在しない track は no-op (audio send / last-touched も出さない = 旧 early return)。
        if !self.cur.song_doc.song().tracks.iter().any(|t| t.id == track_id) {
            return;
        }
        let changed = self.edit_song_checked(|song| {
            let Some(t) = song.tracks.iter_mut().find(|t| t.id == track_id) else {
                return false;
            };
            let changed = (t.pan - p).abs() > f32::EPSILON;
            t.pan = p;
            changed
        });
        if changed {
            self.send_audio(AudioCommand::SetTrackPan { project: self.pk(), track: track_id, pan: p });
        }
        let target = common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Pan);
        self.note_param_written(track_id, target, "Pan".to_string());
    }

    /// EQ / Comp セクションの開閉 (全 ch 一括)。`UiPrefs` だけを触るので
    /// dirty も Undo も動かさない (`docs/plan_channel_strip.md` §8)。
    pub(crate) fn toggle_strip_section(&mut self, section: StripSection) {
        match section {
            StripSection::Comp => {
                self.cur.view.look.strip_comp_open = !self.cur.view.look.strip_comp_open;
            }
            StripSection::Eq => self.cur.view.look.strip_eq_open = !self.cur.view.look.strip_eq_open,
        }
    }

    // -------- Aux send -----------------------------------------------------

    /// 送り先ピッカーの「＋ 新規トラックに送る」。 master 直下の通常 track を
    /// 1 本 (未命名 = 並び順の番号で表示、 r.md #133) 作り、 `src_track_id` から
    /// その track へ send を 1 本張って即座に効果が聞こえるようにする。
    /// 構造変化なので `flush_song_sync` で full-song resend (= schedule 再 compile)。
    /// `action_add_instrument_track` を mirror した構成。
    ///
    /// r.md #136: 出来上がるのは「リターン」 という別種ではなくただの track
    /// (REAPER と同じ統一 bus モデル)。 新 track は送り先として真っさらなので
    /// 閉路は構造上あり得ず、 `can_add_send` の判定は要らない。
    pub(crate) fn action_add_send_to_new_track(&mut self, src_track_id: u32) {
        let Some(id) = self.edit_song(|song| song.alloc_track_id()) else {
            return;
        };
        let track = track_with(|t| {
            t.id = id;
            // 送り先は master 直下に流す。
            t.parent_group_id = None;
        });
        self.edit_song(move |song| song.tracks.push(track));
        self.edit_song(move |song| {
            if let Some(src) = song.tracks.iter_mut().find(|t| t.id == src_track_id) {
                // v29: 新規 send は必ず per-track allocator で安定 id を採番する。
                let send_id = src.alloc_send_id();
                src.sends.push(common::model::Send {
                    id: send_id,
                    dest_track_id: id,
                    gain: 1.0,
                    mode: SendMode::PostFader,
                    enabled: true,
                });
            }
        });
        self.resize_track_peak_display();
        tracing::info!(src_track_id, dest_track_id = id, "added send to new track");
    }

    /// `src_track_id` に `dest_track_id` 宛ての send を 1 本追加。 構造変化
    /// なので full-song resend。 同宛先の重複 send は許す (= Ableton も複数
    /// 同一 return への send を別途持てる訳ではないが、 本 MVP では単純に
    /// append、 picker 側で self-cycle のみ除外)。
    pub(crate) fn add_send(&mut self, src_track_id: u32, dest_track_id: u32) {
        if src_track_id == dest_track_id {
            return;
        }
        let __applied = self.edit_song_checked(|song| {
            // r.md #129 (§5.9): 依存が循環する send は拒否する (循環すると master が無音になる)。
            if !song.can_add_send(src_track_id, dest_track_id) {
                return false;
            }
            let Some(src) = song.tracks.iter_mut().find(|t| t.id == src_track_id) else {
                return false;
            };
            // v29: 新規 send は必ず per-track allocator で安定 id を採番する。
            let send_id = src.alloc_send_id();
            src.sends.push(common::model::Send {
                id: send_id,
                dest_track_id,
                gain: 1.0,
                mode: SendMode::PostFader,
                enabled: true,
            });
            true
        });
        if !__applied {
            return;
        }
        tracing::info!(src_track_id, dest_track_id, "added send");
    }

    /// センド `send_id` を削除。 構造変化 → full-song resend。
    /// その send を狙う SendGain の automation lane / mod routing は、編集後の不変条件
    /// `Song::prune_dangling_param_targets` が同じ undo step で落とす。
    pub(crate) fn remove_send(&mut self, track_id: u32, send_id: u32) {
        // r.md #89 (同件): 落とした SendGain 変調の **深さ**を指していた変調 / レーンの連鎖掃除は、
        // SongDoc の `enforce_edit_invariants` が同じ undo step で担う (r.md #129)。
        let removed = self.edit_song(|song| song.remove_track_send(track_id, send_id)).unwrap_or(false);
        if removed {
            tracing::info!(track_id, send_id, "removed send");
        }
    }

    /// センド `send_id` の `mode` を設定。 tap 位置 (pre/post) は
    /// routing graph に影響するので 構造変化 → full-song resend。
    pub(crate) fn set_send_mode(&mut self, track_id: u32, send_id: u32, mode: SendMode) {
        self.edit_song_checked(|song| {
            let Some(send) = send_mut(song, track_id, send_id) else {
                return false;
            };
            let changed = send.mode != mode;
            send.mode = mode;
            changed
        });
    }

    /// センド `send_id` の `gain` を 0..2 に clamp して設定 + realtime IPC。
    /// `set_track_volume` を mirror — full-song resend しない (= drag 中の
    /// 高頻度更新を audio engine が live re-read する)。 last-touched param も
    /// 更新して `A` キーで send-gain automation lane を生やせるようにする。
    pub(crate) fn set_send_gain(&mut self, track_id: u32, send_id: u32, gain: f32) {
        // send gain も track/master と同じ +6dB 上限 (MAX_TRACK_GAIN) を共有する
        // (r.md #11 sibling: 定数を SSoT にして ceiling を一箇所で決める)。
        let g = gain.clamp(0.0, MAX_TRACK_GAIN);
        if !self.has_send(track_id, send_id) {
            return;
        }
        // 値が変わったときだけ dirty (edit_song_checked が epoch を bump)。
        let changed = self.edit_song_checked(|song| {
            let Some(send) = send_mut(song, track_id, send_id) else {
                return false;
            };
            let changed = (send.gain - g).abs() > f32::EPSILON;
            send.gain = g;
            changed
        });
        if changed {
            self.send_audio(AudioCommand::SetSendGain {
                project: self.pk(),
                track: track_id,
                send_id,
                gain: g,
            });
        }
        let target = common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::SendGain { send_id, legacy_send_idx: None });
        let display_name = self.automation_target_label(track_id, &target);
        self.note_param_written(track_id, target, display_name);
    }

    /// 画面で先頭のセンドの `gain` を設定 (コントローラのセンドのフェーダーは先頭の 1 本を動かす)。
    pub(crate) fn set_first_send_gain(&mut self, track_id: u32, gain: f32) {
        let song = self.cur.song_doc.song();
        let first = song.track_by_id(track_id).and_then(|t| song.sends_in_track_order(t).first().map(|s| s.id));
        if let Some(send_id) = first {
            self.set_send_gain(track_id, send_id, gain);
        }
    }

    /// センド `send_id` の `enabled` を設定 + realtime IPC。 `set_send_gain` と
    /// 同 idiom、 full-song resend しない (= 配線は維持したまま mute)。
    pub(crate) fn set_send_enabled(&mut self, track_id: u32, send_id: u32, enabled: bool) {
        if !self.has_send(track_id, send_id) {
            return;
        }
        let changed = self.edit_song_checked(|song| {
            let Some(send) = send_mut(song, track_id, send_id) else {
                return false;
            };
            let changed = send.enabled != enabled;
            send.enabled = enabled;
            changed
        });
        if changed {
            self.send_audio(AudioCommand::SetSendEnabled {
                project: self.pk(),
                track: track_id,
                send_id,
                enabled,
            });
        }
    }

    fn has_send(&self, track_id: u32, send_id: u32) -> bool {
        self.cur.song_doc.song().track_by_id(track_id).is_some_and(|t| t.sends.iter().any(|s| s.id == send_id))
    }

    pub(crate) fn toggle_track_mute(&mut self, track_id: u32) {
        let Some(Some(muted)) = self.edit_song(|song| {
            let t = song.tracks.iter_mut().find(|t| t.id == track_id)?;
            t.muted = !t.muted;
            // toggle なので値は必ず変化する → edit_song が epoch を bump (autosave)。
            Some(t.muted)
        }) else {
            return;
        };
        let msg = AudioCommand::SetTrackMuted { project: self.pk(), track: track_id, muted };
        self.send_audio(msg);
    }

    /// 戻り値 = 実際に切り替わったか (トラックが無い / 書き出し中の拒否は false)。
    pub(crate) fn toggle_track_solo(&mut self, track_id: u32) -> bool {
        let Some(Some(solo)) = self.edit_song(|song| {
            let t = song.tracks.iter_mut().find(|t| t.id == track_id)?;
            t.solo = !t.solo;
            // toggle なので値は必ず変化する → edit_song が epoch を bump (autosave)。
            Some(t.solo)
        }) else {
            return false;
        };
        let msg = AudioCommand::SetTrackSolo { project: self.pk(), track: track_id, solo };
        self.send_audio(msg);
        true
    }

    /// `S` キーの 1 打。1 打目は待たずにソロを切り替え、同じトラックへの [`DOUBLE_CLICK_INTERVAL`] 以内の
    /// 2 打目はエクスクルーシブソロにする。2 打目は 1 打目の undo step に入る (undo 1 回で押す前に戻る)。
    pub(crate) fn solo_key_tap(&mut self, track_id: u32) {
        let now = std::time::Instant::now();
        // 2 打目で消費する (3 打目は新しい 1 打目)。
        let first = (self.cur.peph.solo_tap.take())
            .filter(|f| f.track == track_id && now.duration_since(f.at) < DOUBLE_CLICK_INTERVAL);
        if let Some(first) = first {
            self.cur.song_doc.rejoin_step(first.step);
            self.exclusive_solo(track_id);
        } else if self.toggle_track_solo(track_id) {
            let step = self.cur.song_doc.event_scope();
            self.cur.peph.solo_tap = Some(crate::state::SoloTap { track: track_id, at: now, step });
        }
    }

    /// `track_id` だけをソロにし、他のトラックのソロを全部外す。engine へはフレーム末の `flush_song_sync` が
    /// 1 回の差し替えで届ける (1 本ずつ送ると、途中のソロの組み合わせが鳴る)。
    fn exclusive_solo(&mut self, track_id: u32) {
        self.edit_song_checked(|song| {
            if song.track_by_id(track_id).is_none() {
                return false;
            }
            let mut changed = false;
            for t in &mut song.tracks {
                let solo = t.id == track_id;
                changed |= t.solo != solo;
                t.solo = solo;
            }
            changed
        });
    }

    pub(crate) fn toggle_track_armed(&mut self, track_id: u32) {
        // r.md #131: 無効なトラックは録音待機にできない (外すのは可 — 無効化は待機を解除済みのはず)。
        let song = self.cur.song_doc.song();
        if !song.track_effectively_enabled(track_id) && !song.track_by_id(track_id).is_some_and(|t| t.armed) {
            self.ui_ephemeral.status_message = "無効なトラックは録音待機にできません".to_string();
            return;
        }
        let Some(Some(armed)) = self.edit_song(|song| {
            let t = song.tracks.iter_mut().find(|t| t.id == track_id)?;
            t.armed = !t.armed;
            // `armed` は永続 field。 mute / solo と同じく edit_song が epoch を bump。
            Some(t.armed)
        }) else {
            return;
        };
        let msg = AudioCommand::SetTrackArmed { project: self.pk(), track: track_id, armed };
        self.send_audio(msg);
        if !armed {
            // r.md #51: arm を外した瞬間に、そのトラックで鳴らしていたモニター音を
            // 止める。 note-off はもう届かない (armed でないので送り先から外れる) ので、
            // ここで消さないと鍵盤を離しても鳴り続ける。
            // 止めるのは台帳の **送った鍵盤** (r.md #130、移調込み)。
            let held: Vec<(u8, u8)> = self
                .cur.recording
                .monitor_notes
                .iter()
                .filter(|((t, _), _)| *t == track_id)
                .map(|(&(_, p), &key)| (p, key))
                .collect();
            for (pitch, key) in held {
                self.cur.recording.monitor_notes.remove(&(track_id, pitch));
                self.send_preview_off(track_id, key);
            }
        }
    }

    /// r.md #129 (Q14): EQ Par の背後に描く device のスペクトラム (`SPECTRUM_BANDS` 帯の dB)。
    /// watch していない / まだ届いていない device は `None`。
    pub fn device_spectrum_db(&self, device_id: u64) -> Option<&[f32]> {
        self.cur.transport.live.device_spectra.get(&device_id).map(|s| &s[..])
    }

    pub(crate) fn rebuild_picker_entries(&mut self) {
        // DB が無くても内蔵 4 種と Parallel は出す (r.md #129)。
        self.ui_ephemeral.browser.generation += 1;
        self.ui_ephemeral.plugin_picker_entries = PluginPickEntry::build_all(self.ipc.plugin_db.as_deref());
    }

    pub(crate) fn refresh_picker_visible(&mut self) {
        // master 選択中は master に挿せるものだけ出す。通常トラックは全種別を混ぜて見せる。
        let master = self.cursor_track_id() == Some(common::model::MASTER_TRACK_ID);
        // 検索クエリは name / vendor に当てる (当て方と並べ方は `fuzzy::search`)。
        // r.md #101: 先頭の `v ` / `i ` / `f ` / `m ` は種別 (Video / Instrument /
        // FX / MIDI FX) の絞り込みで、 残りが name / vendor のクエリ。
        let (category, query) = split_picker_query(&self.ui_ephemeral.plugin_picker_query);
        let candidates = self
            .ui_ephemeral.plugin_picker_entries
            .iter()
            .filter(|e| {
                !master || e.unreadable.is_some() || fits_master(e)
            })
            .filter(|e| e.unreadable.is_some() || category.is_none_or(|want| e.categories.iter().any(|c| c.matches_filter(want))));
        let visible = crate::fuzzy::search(candidates, query, |e| [&e.name, &e.vendor]).into_iter().cloned().collect();
        self.ui_ephemeral.plugin_picker_visible = visible;
        // 絞り込み再計算後はカーソルを先頭に戻す (要件 7)。 query 変更 / target 切替 /
        // rescan 完了で呼ばれるため、 「絞り込みが変わったら先頭にリセット」 が自然。
        self.ui_ephemeral.plugin_picker_cursor = 0;
        self.ui_ephemeral.plugin_picker_reveal = true;
    }

    pub(crate) fn resolve_name(&self, inst: &common::model::PluginInstance) -> String {
        // 本体は free 関数 1 本 (`&AppData` を持たない view からも呼ぶため)。
        // ここで body を複製すると同じ解決規則が 2 箇所に散る。
        crate::app::resolve_plugin_name(&self.ipc.plugin_db, inst)
    }

}

/// master に挿せるか。master bus は audio FX と **映像効果** を持てる (Wave1: master 映像チェーン = master_fx_chain の
/// video device を DAW の画面 1 枚に apply_chain)。instrument / midi-fx だけのものは挿せない。
pub(crate) fn fits_master(e: &PluginPickEntry) -> bool {
    e.categories.iter().any(|c| matches!(c, PluginCategory::Fx | PluginCategory::Video | PluginCategory::Native))
        // master の映像 device は画面にかける shader だけ (配置・可視化・字幕は master では何もしない)。
        && (!e.categories.contains(&PluginCategory::Video) || crate::video_fx::shader_def(&e.id).is_some())
}

/// 読めなかったプラグインの、画面下の 1 行。
fn unreadable_note(db: &common::plugin_db::PluginDatabase) -> Option<String> {
    let kept = |u: &UnreadablePlugin| if db.still_lists(u) { "。前に読めたときの内容で使います" } else { "" };
    let each: Vec<String> = db.unreadable().iter().map(|u| format!("{} ({}{})", u.name(), u.problem.why(), kept(u))).collect();
    (!each.is_empty()).then(|| format!("読めなかったプラグイン: {}", each.join("、")))
}

/// probe subprocess が持ち帰った capability を DB entry へ写す。
/// video 系は外部 plugin では常に false なので probe 結果で上書きしない (builtin 専用)。
fn apply_probe(
    entry: &mut common::plugin_db::PluginEntry,
    probe: &common::port_config::PluginProbe,
) {
    entry.has_note_input = probe.ports.has_note_input;
    entry.has_note_output = probe.ports.has_note_output;
    entry.has_audio_output = probe.ports.has_audio_output;
    entry.has_audio_input = probe.ports.has_audio_input;
    entry.has_embedded_gui = probe.has_embedded_gui;
}

/// r.md #101: プラグインピッカーのクエリ先頭の種別接頭辞を剥がす。
/// `v ` = 映像 / `i ` = 楽器 / `f ` = FX / `m ` = MIDI FX (大文字小文字を区別しない、
/// 接頭辞の後ろは空でもよい = 種別だけで絞る)。 接頭辞が無ければ `(None, 全文)`。
/// 「v」 だけ (空白なし) は接頭辞ではなく通常の検索語 (`vocoder` の途中入力)。
/// 戻りの文字列は前後空白を除いてある (呼び側の `trim()` をここに吸収)。
pub(crate) fn split_picker_query(query: &str) -> (Option<PluginCategory>, &str) {
    let query = query.trim_start();
    let mut chars = query.chars();
    let (Some(head), Some(' ')) = (chars.next(), chars.next()) else {
        return (None, query.trim_end());
    };
    let category = match head.to_ascii_lowercase() {
        'v' => PluginCategory::Video,
        'i' => PluginCategory::Instrument,
        'f' => PluginCategory::Fx,
        'm' => PluginCategory::MidiFx,
        _ => return (None, query.trim_end()),
    };
    (Some(category), chars.as_str().trim())
}

#[cfg(test)]
mod picker_query_tests {
    use super::{PluginCategory, split_picker_query};

    #[test]
    fn prefix_selects_category_and_rest_is_the_text_query() {
        assert_eq!(split_picker_query("v "), (Some(PluginCategory::Video), ""));
        assert_eq!(split_picker_query(" v  "), (Some(PluginCategory::Video), ""));
        assert_eq!(split_picker_query("i  vital"), (Some(PluginCategory::Instrument), "vital"));
        assert_eq!(split_picker_query("F comp"), (Some(PluginCategory::Fx), "comp"));
        assert_eq!(split_picker_query("m arp"), (Some(PluginCategory::MidiFx), "arp"));
    }

    #[test]
    fn no_prefix_without_the_space_or_with_unknown_letter() {
        assert_eq!(split_picker_query("v"), (None, "v"));
        assert_eq!(split_picker_query("vital"), (None, "vital"));
        assert_eq!(split_picker_query("x comp"), (None, "x comp"));
        assert_eq!(split_picker_query("  vital "), (None, "vital"));
        assert_eq!(split_picker_query(""), (None, ""));
    }
}
