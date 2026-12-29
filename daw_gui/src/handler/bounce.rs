//! handler::bounce — bounce (in-place / with-fx / 分離 render)
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use common::audio_take::UNFINISHED_TAKE_SUFFIX;
use crate::state::*;
use crate::app_types::*;
use crate::handler::bounce_batch::{PendingClipFxBounce, mode_name};
use std::path::{PathBuf};
use common::protocol::{AudioCommand, PluginCommand, RenderScope};

impl AppData {
    /// render 出力 WAV の path と `AudioSourcePath` を決める。保存済み
    /// project は `<dir>/bounce/<name><infix>_<ts>.wav`、未保存は bounce_cache (save 時に
    /// `finish_save` が project へ移動 + ProjectRelative 化)。
    /// `infix` は種別の区別 (In Place = `""` / With FX = `"_fx"` / Glue = `"_glue"`)。
    /// 失敗時は status_message を立てて `None`。
    ///
    /// **名前は必ず未使用のものを返す。** 一意化が「サニタイズ済みクリップ名 + ミリ秒」
    /// だけだった頃は、Glue が同名トラックを **同じミリ秒内に**連続採番するので
    /// 2 トラックが同じ WAV を掴み、後の render が前の render を上書きして
    /// 「別トラックの音が鳴る」形で無言に壊れた (同名 clip / 無名 clip / 非 ASCII 名は
    /// サニタイズで潰れて同名になるので、通常操作で普通に踏む)。
    pub(crate) fn bounce_output_path(
        &mut self,
        clip_name: &str,
        infix: &str,
    ) -> Option<(PathBuf, common::model::AudioSourcePath)> {
        self.reserve_wav_path(crate::media_dest::MediaPool::Bounce, "Bounce", clip_name, "bounce", infix, ".wav")
    }

    /// 録音 1 本の書き先を決める。書いている間のファイルは [`UNFINISHED_TAKE_SUFFIX`] の名前で (どの掃除も消さない)、
    /// 戻り値の 2 つ目 (曲に記録するパス) は、クリップになったときの普通の名前。
    pub(crate) fn reserve_take_path(&mut self, name: &str) -> Option<(PathBuf, common::model::AudioSourcePath)> {
        self.reserve_wav_path(crate::media_dest::MediaPool::Samples, "録音", name, "track", "_rec", UNFINISHED_TAKE_SUFFIX)
    }

    /// `pool` の置き場と、そのフォルダ (無ければ作る)。使えなければ理由を status に出して `None`。
    fn wav_dir(&mut self, pool: crate::media_dest::MediaPool, what: &str) -> Option<(crate::media_dest::MediaDest, PathBuf)> {
        let dest = self.media_dest(pool, what)?;
        let dir = dest.dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.ui_ephemeral.status_message = format!("{what}: {} 作成失敗: {e}", dir.display());
            return None;
        }
        Some((dest, dir))
    }

    /// engine に書かせる WAV の置き先を `pool` に 1 つ予約する ([`Self::bounce_output_path`] の本体。
    /// 録音 ([`Self::reserve_take_path`]) も使う)。名前は `<name をサニタイズ><infix>_<ts>.wav` で、`name` が空なら `fallback`。
    /// `what` は失敗を status に出すときの見出し。`suffix` は予約するファイルの名前の終わりで、戻り値の 2 つ目 (曲に記録する
    /// パス) では `.wav` になる。
    fn reserve_wav_path(
        &mut self,
        pool: crate::media_dest::MediaPool,
        what: &str,
        name: &str,
        fallback: &str,
        infix: &str,
        suffix: &str,
    ) -> Option<(PathBuf, common::model::AudioSourcePath)> {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64 % 100_000_000)
            .unwrap_or(0);
        let safe_name = crate::import_audio::sanitize_stem(name, fallback);
        let (dest, dir) = self.wav_dir(pool, what)?;
        // **空ファイルを作って名前を予約する。** `exists()` を見るだけでは足りない —
        // Glue は render を 1 本も走らせる前に全 job の path を採番するので、
        // まだ誰もファイルを書いていない時点で同じ名前を 2 回返してしまう。
        // `create_new` は「無いときだけ作る」ので、同一ミリ秒でも他プロセスとでも衝突しない
        // (render の `WavWriter::create` がこの空ファイルを上書きする)。
        let unique_in = |dir: &std::path::Path| -> String {
            let mut n = 0u32;
            loop {
                let stem = if n == 0 {
                    format!("{safe_name}{infix}_{ts:08}")
                } else {
                    format!("{safe_name}{infix}_{ts:08}_{n}")
                };
                if dir.join(format!("{stem}.wav")).exists() {
                    n += 1;
                    continue;
                }
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dir.join(format!("{stem}{suffix}")))
                {
                    Ok(_) => return stem,
                    // 予約できない (権限等) なら名前だけ返す — render 側が同じ理由で
                    // 失敗して status に出る。無限ループにはしない。
                    Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return stem,
                    Err(_) => n += 1,
                }
            }
        };
        let stem = unique_in(&dir);
        Some((dir.join(format!("{stem}{suffix}")), dest.audio_path(&format!("{stem}.wav"))))
    }

    /// 焼く間は編集を受けず、engine は対象だけにした song を持つ。その前に、録音 (ほかのタブのものも) と、録っているつまみを録り終えて engine へ
    /// 送っておく (残すと、フレーム末の [`Self::flush_song_sync`] が曲全体を送り直し、焼いている song を上書きする)。
    /// 断る理由を全部確かめた後に呼ぶ。
    pub(crate) fn settle_song_before_bake(&mut self) {
        self.end_recordings_for_bake();
        self.end_param_recordings();
        self.flush_song_sync();
    }

    /// 歌唱トラックで、載っている builtin VOICEVOX の device id (合成を待ってから焼く)。
    fn vocal_synth_device(&self, target: ClipKey) -> Option<u64> {
        let track = self.cur.song_doc.song().track_by_id(target.track_id)?;
        track.is_voicevox_vocal().then(|| self.vocal_builtin_plugin_id(track)).flatten()
    }

    /// クリップ `target` を焼けるか。`Err` = 焼けない理由。
    fn check_bounceable(&self, target: ClipKey) -> Result<(), String> {
        let song = self.cur.song_doc.song();
        let Some(clip) = song.clip_by_key(target) else {
            return Err("Bounce: 対象クリップが消えました".into());
        };
        // r.md #131: 無効なトラックは実行系に居ない (plugin も host から降りている) ので焼けない。焼くと無音 /
        // 素通しの音でクリップを置き換えてしまう。
        if !song.track_effectively_enabled(target.track_id) {
            return Err("Bounce: 無効なトラックは焼けません (有効にしてから)".into());
        }
        // bounce 可能なのは Audio / Midi (= 歌唱含む) のみ。Automation/Video/Image/Text は対象外。
        use common::model::ClipContent;
        if !matches!(song.clip_contents.get(&clip.content_id), Some(ClipContent::Midi(_) | ClipContent::Audio(_))) {
            return Err("Bounce: audio / MIDI / 歌唱クリップのみ対象です".into());
        }
        if clip.start_beat + clip.length_beats <= clip.start_beat.max(0.0) {
            return Err("Bounce: clip 長が 0 です".into());
        }
        Ok(())
    }

    /// クリップ 1 つの offline render を始める。対象のトラックだけにした song
    /// ([`common::model::Song::isolated_clip`]) を engine に LoadSong し、
    /// In Place は素材の音 (`RenderScope::Sources`)、With FX は device チェーンまで (`RenderScope::PostFx`) を焼く。
    /// 歌唱の合成待ちは `request_bounce` が前段で行い、完了は `handle_bounce_clip_fx_complete` が受ける。
    /// `Ok` = 焼き始めた (または読み込み待ちに預けた)。`Err` = 焼けない理由。
    pub(crate) fn start_clip_bounce(&mut self, target: ClipKey) -> Result<(), String> {
        // 書き出し / 解析 / Glue の焼き込みも同じ offline render を使う (engine は同時 1 本)。
        if self.refuse_render("Bounce") {
            return Err(self.ui_ephemeral.status_message.clone());
        }
        // 歌唱の合成待ち (`request_bounce`) の間に plugin を足していれば、焼き始める瞬間にもう一度待つ
        // (確定したら `request_bounce` からやり直す = 合成が最新かも確かめ直す)。
        if self.offline_render_must_wait() {
            self.defer_render(PendingRender::Bounce { target });
            return Ok(());
        }
        // 合成を待つ間に録り始めた歌は、録り終えた曲で合成からやり直す (待っていた合成には入っていない)。
        if self.cur.recording.requested && self.vocal_synth_device(target).is_some() {
            return self.request_bounce(target);
        }
        let Some(mode) = self.cur.pipc.bounce_batch.as_ref().map(|b| b.mode) else {
            return Err("Bounce: 中止されました".into());
        };
        self.check_bounceable(target)?;
        let song = self.cur.song_doc.song();
        let clip_name = song.clip_by_key(target).map(|c| song.content_name(c.content_id).to_string()).unwrap_or_default();
        let infix = match mode {
            BounceMode::InPlace => "",
            BounceMode::WithFx => "_fx",
        };
        let Some((out_path, source_path)) = self.bounce_output_path(&clip_name, infix) else {
            return Err(self.ui_ephemeral.status_message.clone());
        };
        // ここから先は断らない (断ると、焼かないのに録音だけが終わる)。焼くのは録り終えた曲。
        self.settle_song_before_bake();
        let song = self.cur.song_doc.song();
        let (Some(clip), Some(isolated)) = (song.clip_by_key(target).cloned(), song.isolated_clip(target)) else {
            return Err("Bounce: 対象クリップが消えました".into());
        };
        let content = song.clip_contents.get(&clip.content_id).cloned().unwrap_or_default();
        // r.md #54: 範囲は **拍のまま** engine へ送る (拍→サンプル換算は
        // `beats_to_samples` = tempo automation を積分する SSoT 一本)。定数 BPM で
        // ここで換算していた旧形は、テンポカーブのある曲で bounce した WAV の
        // 長さが clip 長とずれた。
        let start_beat = clip.start_beat.max(0.0);
        let end_beat = clip.start_beat + clip.length_beats;
        // In Place は元のクリップを置き換える = 焼いた音が再生時にトラックの fx / フェーダーをもう一度通るので、
        // 素材の音だけを焼く (音声入力も持つ楽器が主役なら、そこまで通して直後へ戻す)。
        // With FX は別トラックに置いて元をミュートし、フェーダーとそこから先は元トラックから
        // 写すので、device チェーンまで (`common::model::bounce_ops`)。どちらも master の段は通さない
        // (再生時に master をもう一度通る)。
        let (scope, after_instrument) = match mode {
            BounceMode::InPlace => {
                let route = song.bake_route(target.track_id, [&content]);
                (route.scope(), route.after_instrument)
            }
            BounceMode::WithFx => (RenderScope::PostFx, false),
        };
        self.ui_ephemeral.status_message =
            format!("{}: '{clip_name}' を render 中...{}", mode_name(mode), self.bounce_progress());
        self.cur.pipc.pending_clip_fx_bounce = Some(PendingClipFxBounce {
            source: target,
            clip,
            content,
            clip_name,
            out_path: out_path.clone(),
            source_path,
            after_instrument,
        });
        // clip bounce は plugin 状態 (tail / ramp / sidechain) を積み上げてから範囲に入る必要があるので曲頭から走る。
        self.send_bake(isolated, out_path, target, (start_beat, end_beat), true, scope);
        Ok(())
    }

    /// 焼き込み 1 本 (Bounce の 1 クリップ / Glue の 1 トラック) を engine へ投げる。`isolated` は対象のトラックだけを
    /// 残した song、`range` は拍。完了は `BounceClipFxComplete`、engine の song は
    /// [`Self::restore_engine_song_after_bounce`] が戻す。
    ///
    /// `isolated` の送出は epoch flush とは独立の明示経路 (song_doc の編集ではないので edit_epoch は変わらず、
    /// last_synced_epoch も触らない → frame flush は no-op のままで上書きしない)。
    ///
    /// 焼く plugin は、直前まで鳴っていた音を持ち越さないよう初期化してから描く。live を止めるのは engine なので、
    /// 頼むのは engine が止めたと知らせてから ([`Self::reinit_plugins_for_bake`])。
    pub(crate) fn send_bake(
        &mut self,
        isolated: common::model::Song,
        path: PathBuf,
        source: ClipKey,
        (start_beat, end_beat): (f64, f64),
        warm: bool,
        scope: RenderScope,
    ) {
        let mut device_ids: Vec<u64> =
            isolated.tracks.iter().flat_map(|t| common::model::played_plugin_ids(&t.devices, scope)).collect();
        device_ids.retain(|id| self.cur.pipc.loaded_devices.contains_key(id));
        self.ipc.bake_request += 1;
        let request = self.ipc.bake_request;
        let clean_start = (!device_ids.is_empty()).then_some(request);
        self.cur.pipc.bake_reinit = clean_start.map(|request| (request, device_ids));
        // engine のマスター音量は atomic なので、送る Song に合わせて明示的に揃える (焼き込みは master の段を通さない
        // scope なので値は効かない)。「engine が持つ song と master_gain は常に一致する」を LoadSong の全送出点で保つ。
        self.send_audio(AudioCommand::SetMasterGain { project: self.pk(), gain: isolated.master_gain });
        self.send_audio(AudioCommand::LoadSong { project: self.pk(), song: isolated });
        self.send_plugin(PluginCommand::SetRenderMode(common::protocol::RenderMode::Offline));
        self.send_audio(AudioCommand::BounceClipFxOnline {
            project: self.pk(),
            path,
            source_track: source.track_id,
            source_clip: source.clip_id,
            start_beat,
            end_beat,
            warm,
            scope,
            clean_start,
        });
    }

    /// `AudioEvent::BakeAwaitsPlugins`: engine が live を止めたので、焼く plugin を初期化する。
    pub(crate) fn reinit_plugins_for_bake(&mut self, request: u64) {
        let Some((_, device_ids)) = self.cur.pipc.bake_reinit.take_if(|(r, _)| *r == request) else { return };
        self.send_plugin(PluginCommand::ReinitDevices { project: self.pk(), device_ids, request });
    }

    /// `AudioEvent::BakeReleasesPlugins`: 焼き終えたので、plugin を実時間の処理に戻す。engine は、戻った知らせ
    /// (`PluginEvent::BakeReleased`) まで全部のタブの再生を止めているので、host が居なければ待たせない。
    pub(crate) fn release_plugins_from_bake(&mut self, request: u64) {
        if self.ipc.plugin_tx.is_some() {
            self.send_plugin(PluginCommand::ReleaseFromBake { request });
        } else {
            self.send_audio(AudioCommand::BakePluginsReleased { request });
        }
    }

    /// track の builtin VOICEVOX device の安定 device id を返す
    /// (`sync_vocal_metadata` と同じ解決)。device 未挿入 / load 未確定
    /// (load 完了通知前 = `loaded_devices` に居ない) なら `None`。
    pub(crate) fn vocal_builtin_plugin_id(&self, track: &common::model::Track) -> Option<u64> {
        track
            .plugins()
            .find(|d| {
                d.format == common::plugin_format::PluginFormat::Builtin
                    && d.plugin_id == common::plugin_db::BUILTIN_ID_VOICEVOX
            })
            .map(|d| d.id)
            .filter(|id| self.cur.pipc.loaded_devices.contains_key(id))
    }

    /// 1 クリップの bounce の入口 (`pump_bounce_batch` / 読み込み待ちからの再開)。歌唱トラックは合成が非同期 HTTP で走り、 offline render が
    /// 合成完了前に終わると無音になるため、 metadata を flush して `PrepareVocalSynth` を
    /// 送り、 plugin host の `VocalSynthReady`（builtin の synth 世代が最新メタデータまで
    /// 進んだ通知）を待ってから `start_clip_bounce` する。歌唱以外 (Audio / 通常 MIDI)、
    /// または plugin_id 未確定なら即 `start_clip_bounce`。
    ///
    /// plugin の読み込みが残っていれば、歌唱かどうかを決める前に確定を待つ (`PendingRender::Bounce`、読み込み待ち
    /// からの再開もここ) — 読み込み中の VOICEVOX は `vocal_builtin_plugin_id` に出ないので、待たずに決めると合成を
    /// 待たずに焼く。戻り値は [`Self::start_clip_bounce`] と同じ。
    pub(crate) fn request_bounce(&mut self, target: ClipKey) -> Result<(), String> {
        if self.refuse_render("Bounce") {
            return Err(self.ui_ephemeral.status_message.clone());
        }
        self.check_bounceable(target)?;
        if self.offline_render_must_wait() {
            self.defer_render(PendingRender::Bounce { target });
            return Ok(());
        }
        // 歌唱トラック + builtin plugin_id 解決済み → 合成完了を待ってから render。
        let Some(device_id) = self.vocal_synth_device(target) else {
            return self.start_clip_bounce(target);
        };
        // 置き場が無ければ、録音を終える前に断る。
        if self.wav_dir(crate::media_dest::MediaPool::Bounce, "Bounce").is_none() {
            return Err(self.ui_ephemeral.status_message.clone());
        }
        // 合成は録り終えた曲で頼む (焼き始めてから録り終えると、合成した歌が古くなる)。
        self.end_recording_for_bake();
        self.cur.pipc.pending_vocal_synth_bounce = Some(PendingVocalSynthBounce { target, sung: None });
        // r.md #27: bounce は合成完了 (`VocalSynthReady`) を待つので、metadata が
        // 前回送信と不変でも必ず再送して synth 世代を進める。差分キャッシュを迂回
        // するため該当 device の entry を落としてから flush する (= 直前の合成が
        // engine 未起動等で失敗していても bounce で確実に再試行される)。
        self.cur.pvv.voicevox_metadata_sent.remove(&device_id);
        self.sync_vocal_metadata();
        let sung = self.cur.pvv.voicevox_metadata_sent.get(&device_id).cloned();
        self.cur.pipc.pending_vocal_synth_bounce = Some(PendingVocalSynthBounce { target, sung });
        self.await_vocal_synth(&[device_id]);
        self.ui_ephemeral.status_message = format!("Bounce: 歌唱を合成中...{}", self.bounce_progress());
        Ok(())
    }

    /// 合成を待っている間に、Bounce する歌が変わったか (歌詞を直した・ノートを動かした・漢字の読みが届いた)。歌詞の欄に打ちかけの字もここで
    /// 曲に書く。
    pub(crate) fn sung_changed_since_asked(&mut self, device_id: u64) -> bool {
        self.write_typed_lyric();
        self.sync_vocal_metadata();
        let Some(asked) = &self.cur.pipc.pending_vocal_synth_bounce else { return false };
        asked.sung.as_ref() != self.cur.pvv.voicevox_metadata_sent.get(&device_id)
    }

    /// bounce 完了/失敗時に、 `start_clip_bounce` が `LoadSong(isolated)` で退避させた
    /// audio engine の song を full song へ戻す。 これは epoch flush とは独立の明示
    /// 直接 send: isolated 送出も restore も edit_epoch を動かさないので
    /// `flush_song_sync` は no-op (epoch 一致) のまま = 自力で full song を送り直さ
    /// ないと engine が isolate された 1 トラックのままになる。 ARA 等の派生同期は不要
    /// (song 内容は bounce 前と同一)。**歌唱のメタデータだけは送り直す** — 焼いている間は書いた音
    /// (移調 0、r.md #130 Q8) で送っていたので、移調込みへ戻す (差分キャッシュの比較で、移調していない曲や
    /// 歌唱でない bounce では何も送らない)。
    pub(crate) fn restore_engine_song_after_bounce(&mut self) {
        let song = self.cur.song_doc.song().clone();
        // LoadSong の全送出点でマスター音量を Song に揃える (bounce 側の送出と同じ規則)。
        self.send_audio(AudioCommand::SetMasterGain { project: self.pk(), gain: song.master_gain });
        self.send_audio(AudioCommand::LoadSong { project: self.pk(), song });
        self.sync_vocal_metadata();
    }

    /// いま **焼いている** (歌唱の合成待ち / offline render 中の) トラック。そのトラックの歌唱メタデータは書いた音
    /// (移調 0) で送る (r.md #130 Q8: 焼いた音はもう一度移調に追従する)。
    pub(crate) fn baking_vocal_track(&self) -> Option<u32> {
        let pipc = &self.cur.pipc;
        pipc.pending_vocal_synth_bounce
            .as_ref()
            .map(|p| p.target.track_id)
            .or_else(|| pipc.pending_clip_fx_bounce.as_ref().map(|p| p.source.track_id))
    }

    /// PR-C: BounceClipFxOnline 完了通知の処理。 SetRenderMode(Realtime)
    /// で bookend 解除して、結果を `handler::bounce_batch` へ渡す (残りを焼き、全部そろったら置く)。
    pub(crate) fn handle_bounce_clip_fx_complete(
        &mut self,
        path: PathBuf,
        source_track: u32,
        source_clip: u32,
        error: Option<String>,
        frames: u64,
    ) {
        let Some(pending) = self.cur.pipc.pending_clip_fx_bounce.take() else {
            // 対応する pending が無い completion (respawn 後の残骸等)。 render mode
            // だけ防御的に Realtime へ戻す。
            self.send_plugin(PluginCommand::SetRenderMode(
                common::protocol::RenderMode::Realtime,
            ));
            tracing::warn!("BounceClipFxComplete with no pending bounce; ignoring");
            return;
        };
        if pending.source != (ClipKey { track_id: source_track, clip_id: source_clip }) || pending.out_path != path {
            tracing::warn!(
                ?path,
                source_track,
                source_clip,
                "BounceClipFxComplete identifier mismatch with pending; ignoring"
            );
            // 進行中の本命 bounce の追跡 (と Offline render mode) は壊さない。
            self.cur.pipc.pending_clip_fx_bounce = Some(pending);
            return;
        }
        // bookend を Realtime に戻す (= 失敗時も忘れず)。
        self.send_plugin(PluginCommand::SetRenderMode(
            common::protocol::RenderMode::Realtime,
        ));
        let result = match error {
            Some(err) => Err(format!("Bounce 失敗: {err}")),
            None if frames == 0 => Err("Bounce: render 結果が空です (= silence のみ?)".into()),
            None => Ok(frames),
        };
        self.finish_bounce_clip(pending, result);
    }

}
