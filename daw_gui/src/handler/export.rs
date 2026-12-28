//! handler::export — WAV/MIDI/MP4 export の range/実行 + file dialog
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use std::path::{Path, PathBuf};
use common::protocol::{AudioCommand, PluginCommand, WavExportKind};

/// 範囲の直前の書き出しの置き場所。隣の `.vis` が [`common::vis_sidecar::VisSidecar::lead_path`] になる。
fn lead_wav(wav: &Path) -> PathBuf {
    wav.with_extension("lead.wav")
}

/// 動画書き出しの前段の一時ファイルの名前の頭 (pid が続く)。
const TEMP_WAV_PREFIX: &str = "daw01_export_audio_";

impl AppData {
    /// 動画書き出しの前段で作った **temp 一式** (WAV + その隣の sidecar) を消す。
    ///
    /// WAV だけ消して sidecar を残していた箇所が 3 つあり (完了 / 音声キャンセル /
    /// 音声失敗)、`%TEMP%\daw01_export_audio_{pid}.wav` は pid が同じ間ずっと同じ名前が
    /// 再利用されるので、消し残しがそのまま溜まっていた。「何を消すか」を 1 か所に
    /// 集めて、sidecar が増えたときに 3 箇所へ足し忘れないようにする。
    pub(crate) fn remove_export_temp_wav(&mut self) {
        let Some(wav) = self.cur.transport.export_temp_wav.take() else {
            return;
        };
        for wav in [lead_wav(&wav), wav] {
            let _ = std::fs::remove_file(
                common::mod_sidecar::ModEnvSidecar::sidecar_path(&wav),
            );
            let _ = std::fs::remove_file(
                common::launcher_sidecar::LauncherSidecar::sidecar_path(&wav),
            );
            let _ = std::fs::remove_file(common::vis_sidecar::VisSidecar::sidecar_path(&wav));
            let _ = std::fs::remove_file(common::live_sidecar::sidecar_path(&wav));
            let _ = std::fs::remove_file(&wav);
        }
    }

    /// 曲の途中からの動画書き出しで、可視化が遡る音を録るために先に書き出す範囲 (拍)。要らなければ `None`。
    ///
    /// 範囲の書き出しは「その位置で再生を押した音」にするため範囲の頭から走る (前から走らせると、鳴り残りが混ざる)。
    /// 前の音は別に 1 回書き出して録り、plugin は本番の前にもう一度初期化する。
    fn visualizer_lead_range(&self, range: Option<(f64, f64)>) -> Option<(f64, f64)> {
        let (start, _) = range.filter(|(start, _)| *start > 0.0)?;
        let song = self.cur.song_doc.song();
        let secs = song
            .tracks
            .iter()
            .flat_map(|t| common::video_fx::active_visualizers(song, t).map(move |v| (t, v)))
            .map(|(t, (inst, kind))| crate::visualizer::lookback_secs(inst, kind, &t.automation_lanes))
            .fold(0.0, f64::max);
        let from = (self.song_beat_to_seconds(start) - secs).max(0.0);
        let song_at = |s: f64| common::tempo_map::TempoMap::from_song(song).seconds_to_beat(s);
        (secs > 0.0).then(|| (song_at(from).clamp(0.0, start), start)).filter(|(a, b)| b > a)
    }

    /// 範囲の直前の書き出しが終わった: 範囲の本番を始める。直前の書き出しでなければ `false`。失敗していたら、前の音は
    /// 無かったものとして進む (可視化の出だしが無音から始まるだけで、音は変わらない)。
    pub(crate) fn begin_main_export_after_lead(&mut self, error: Option<&str>) -> bool {
        let (Some(pending), Some(wav)) = (&mut self.cur.transport.pending_video_export, &self.cur.transport.export_temp_wav) else {
            return false;
        };
        if !std::mem::take(&mut pending.rendering_lead) {
            return false;
        }
        if let Some(error) = error {
            tracing::warn!(error, "visualizer lead render failed; visualizers start from silence");
        }
        let (wav, range) = (wav.clone(), pending.range_beats);
        self.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });
        self.cur.transport.export_progress_at = Some(std::time::Instant::now());
        let kind = self.main_render_kind();
        self.begin_wav_export(wav, range, kind);
        true
    }

    /// レンジピッカーを開くときの既定範囲 (拍)。 ループ範囲が設定されていれば
    /// それを既定にし、 無ければ全曲 (0..曲末) にフォールバックする。
    /// ループ範囲は session state (`transport.loop_region`) が所有する SSoT で、
    /// transport の再生ループと同じ値を使う (= 「ループしている区間をそのまま
    /// 書き出す」 という DAW で一般的な既定)。 ON/OFF は見ない (帯が引いてあれば
    /// その範囲が「今の関心領域」)。 末尾は最低 `MIN_EXPORT_RANGE_BEATS` を保証する。
    pub(crate) fn default_export_range(&self) -> (f64, f64) {
        let (start, end) = self
            .cur.transport
            .loop_region
            .range()
            .unwrap_or((0.0, common::timing::song_end_beat(self.cur.song_doc.song())));
        let start = start.max(0.0);
        (start, end.max(start + MIN_EXPORT_RANGE_BEATS))
    }

    /// Export WAV / Video を押したときに、 まず書き出す **時間範囲**
    /// (拍) を選ぶレンジピッカーモーダルを開く。 デフォルト窓は `default_export_range`
    /// = ループ範囲 (設定されていれば) / 無ければ全曲。 確定 (`ConfirmExportRange`)
    /// で `kind` に応じた既存の export action (file dialog) を起動する。 Ardour /
    /// REAPER の time-selection export と同じ「範囲を指定して書き出す」 UX。
    pub(crate) fn open_export_range_picker(&mut self, kind: ExportRangeKind) {
        self.open_export_range_picker_with(kind, false);
    }

    /// `screen` = DAW の画面ごと書き出すチェックの初期値 (Mp4 だけ意味を持つ)。
    pub(crate) fn open_export_range_picker_with(&mut self, kind: ExportRangeKind, screen: bool) {
        // engine の offline render は同時に 1 本。走っている / 読み込み待ちで開始を待っている描画があれば、範囲と
        // 保存先を選ばせる前に断る (選ばせてから断ると入力が無駄になる)。
        if self.refuse_render_while_another(kind.name()) {
            return;
        }
        // 動画の保存先の選択が開いたままなら、範囲を選ばせる前に知らせる。
        let ui = &mut self.ui_ephemeral;
        if matches!(kind, ExportRangeKind::Mp4) && ui.export_dialog.tell_still_open(&mut ui.status_message) {
            return;
        }
        let (start_beat, end_beat) = self.default_export_range();
        self.ui_ephemeral.export_range_picker = Some(ExportRangePicker {
            start_beat,
            end_beat,
            kind,
            // 既定はプロジェクト現在値 (= 1920x1080 / 30)。 dropdown で
            // 変更した値は per-export override として確定時に運ばれる。
            resolution: self.cur.song_doc.song().video_resolution,
            framerate: self.cur.song_doc.song().video_framerate,
            screen,
        });
    }

    /// レンジピッカー確定。 選んだ拍範囲を kind に応じて変換し、 元の
    /// export action を起動する。 画面に出ている範囲をそのまま渡す
    /// (「曲末以降は全曲」 と読み替えると、 その範囲より短く切れる)。
    pub(crate) fn confirm_export_range(&mut self) {
        let Some(picker) = self.ui_ephemeral.export_range_picker.take() else {
            return;
        };
        let range_beats = Some((picker.start_beat, picker.end_beat));
        match picker.kind {
            ExportRangeKind::Wav => {
                let dialog = rfd::FileDialog::new().add_filter("WAV", &["wav"]);
                self.spawn_file_dialog(
                    dialog,
                    FileDialogMode::Save,
                    FileDialogKind::ExportWav { range: range_beats },
                );
            }
            // r.md #54: ファイルを書かないのでダイアログ無しでそのまま走る。
            ExportRangeKind::Loudness => self.begin_loudness_analysis(range_beats),
            ExportRangeKind::Mp4 => {
                // picker で選んだ出力解像度 / fps / 画面ごとかを後段へ運ぶ。
                let opts = crate::state::transport::VideoExportOpts {
                    resolution: picker.resolution,
                    framerate: picker.framerate,
                    screen: picker.screen,
                };
                self.action_open_export_mp4_dialog(range_beats, opts);
            }
        }
    }

    /// r.md #54: ワンクリック範囲プリセットを拍範囲へ解決する。
    /// 対象が存在しなければ `None` (ボタンを無効表示にする根拠にもなる)。
    ///
    /// 拍のまま返すのが要点 — 拍→サンプル換算は daw_audio の
    /// `beats_to_samples` (tempo automation を積分する SSoT) だけが行う。
    pub(crate) fn export_range_from_source(
        &self,
        source: ExportRangeSource,
    ) -> Option<(f64, f64)> {
        let song = self.cur.song_doc.song();
        match source {
            ExportRangeSource::Loop => self.cur.transport.loop_region.range(),
            // 通常クリップ面と automation 面のどちらで選んでいても拾う
            // (last-selection-wins の面判定はここでは不要 — 両方の bounding を取る)。
            ExportRangeSource::Selection => {
                match (
                    self.arrange_selection_beat_span(false),
                    self.arrange_selection_beat_span(true),
                ) {
                    (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                }
            }
            // プレイヘッドが乗っているセクション (無ければ最初のセクション)。
            ExportRangeSource::Section => {
                let at = self.cur.transport.playhead_beat.unwrap_or(0.0);
                song.sections
                    .iter()
                    .find(|s| at >= s.start_beat && at < s.end_beat())
                    .or_else(|| song.sections.first())
                    .map(|s| (s.start_beat, s.end_beat()))
            }
            ExportRangeSource::Whole => Some((0.0, common::timing::song_end_beat(song))),
        }
        .filter(|(s, e)| e > s)
    }

    /// 保存先が決まった WAV 書き出しを始める (`FileDialogKind::ExportWav` の後段と、読み込み待ちからの再開の共通の口)。
    /// plugin の読み込みが残っていれば確定を待ってから始める (`PendingRender::Wav`)。
    pub(crate) fn export_wav_to(&mut self, path: PathBuf, range: Option<(f64, f64)>) {
        // audio engine が死んでいる (respawn 失敗 / crash-loop give-up で
        // audio_tx=None) と、ExportWav は send_audio に黙って drop される。
        // ここで export_stage を立ててしまうと完了通知が永遠に来ず overlay
        // + 入力 gate で GUI が永久ロックする。先にガードして start しない。
        if self.ipc.audio_tx.is_none() {
            self.ui_ephemeral.status_message =
                "音声エンジンが利用できないため WAV 書き出しを開始できません".into();
            return;
        }
        if self.refuse_render_while_another(ExportRangeKind::Wav.name()) {
            return;
        }
        if self.offline_render_must_wait() {
            return self.defer_render(PendingRender::Wav { path, range });
        }
        self.ui_ephemeral.status_message = "WAV 書き出し中...".to_string();
        // 止めてから編集を締める (録音の後始末も曲の編集)。
        self.stop();
        // 進捗オーバーレイ（modal）を即表示。最初の `ExportWavProgress` が
        // 来るまでは 0% 表示、以降 daw_audio の freewheel 進捗で更新、
        // `ExportWavComplete` で None に戻して閉じる。これで WAV export 中
        // の入力 gate / 再生抑止も video と同様に効く。
        self.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });
        self.cur.transport.export_progress_at = Some(std::time::Instant::now());
        // standalone WAV export — stop → reinit plugins →
        // (on PluginsReinitDone) ExportWav。begin_wav_export が再生停止 /
        // LoadSong / SetRenderMode(Offline) / 全 plugin 再初期化を行う。
        // modulation は音に焼き込み済みなので `.modenv` sidecar は書かない。
        self.begin_wav_export(path, range, WavExportKind::Audio);
    }

    /// begin an offline WAV export the right way — stop playback,
    /// push the latest song + offline render mode, then **reinitialise every
    /// plugin** (deactivate→activate) for a clean cold render before the render
    /// runs. The actual `ExportWav` is sent on `AppEvent::PluginsReinitDone`
    /// (see the handler) once the plugin host confirms the reinit. Without the
    /// reinit a synth holding a live voice (VCV Rack 2) bleeds into the head;
    /// CLAP `reset()` alone does not clear it. Used by both the standalone WAV
    /// export and the video export's audio render.
    pub(crate) fn begin_wav_export(
        &mut self,
        path: std::path::PathBuf,
        range: Option<(f64, f64)>,
        kind: WavExportKind,
    ) {
        // 書き出しは freewheel render。 先に停止する (live dispatch と export
        // dispatch が同じ plugin host worker slot で衝突するのを防ぐ)。
        // r.md #51: `is_playing` で条件を付けない。 これは観測値なので、走り始めた
        // 直後は false のことがあり、そこで Stop を送らないと engine が走ったまま
        // freewheel に入り、書き出し後に勝手に再生が続く。 stop() は録音セッションの
        // クローズも兼ねる (録音中の書き出しで Rec が点きっぱなしにならない)。
        self.stop();
        self.cur.transport.pending_export = Some((path, range, kind));
        self.cur.transport.export_cancel_requested = false;
        self.prepare_offline_render();
    }

    /// 曲のオフライン描画 (書き出し / ラウドネス解析) の前段: 最新の曲を届け、plugin を Offline にし、歌を描き終えるのを
    /// 待ってから、全 plugin を deactivate→activate で初期化する。済むと [`PluginEvent::PluginsReinitDone`] で、控えて
    /// おいた描画 (`pending_export` / `LoudnessPhase::AwaitingReinit`) が走る。
    ///
    /// [`PluginEvent::PluginsReinitDone`]: common::protocol::PluginEvent::PluginsReinitDone
    pub(crate) fn prepare_offline_render(&mut self) {
        // ensure-synced: freewheel 開始前に最新 song + project_dir を daw_audio へ
        // 確実に届ける (SetRenderMode(Offline) より前)。 epoch 未変化 (= frame flush
        // 済) なら no-op で engine は既に最新を持つ。
        self.flush_song_sync();
        self.send_plugin(PluginCommand::SetRenderMode(
            common::protocol::RenderMode::Offline,
        ));
        // r.md #75: 歌はフレーズ単位で出来た順に鳴らすので、待たずに描くと途中までの歌が焼かれる。全 VOICEVOX device に
        // 最新のメタデータを流し直して、描き終えるのを待つ ([`Self::vocal_synth_ready`])。
        let devices = self.all_vocal_synth_device_ids();
        if devices.is_empty() {
            self.send_plugin(PluginCommand::ReinitAllPlugins { project: Some(self.pk()) });
            return;
        }
        for &device_id in &devices {
            // bounce と同じ理由で差分キャッシュを迂回する (前回失敗していても再試行し、
            // 合成世代を必ず 1 つ進めて `VocalSynthReady` を確実に返させる)。
            self.cur.pvv.voicevox_metadata_sent.remove(&device_id);
        }
        self.sync_vocal_metadata();
        self.cur.pipc.pending_vocal_synth_export = devices.iter().copied().collect();
        self.await_vocal_synth(&devices);
    }

    /// `devices` の歌を描き終えるのを待ち始める。返事は [`Self::vocal_synth_ready`] へ来る。
    pub(crate) fn await_vocal_synth(&mut self, devices: &[u64]) {
        self.cur.pipc.vocal_synth_request += 1;
        let request = self.cur.pipc.vocal_synth_request;
        for &device_id in devices {
            self.send_plugin(PluginCommand::PrepareVocalSynth { device: self.dev(device_id), request });
        }
    }

    /// `PluginEvent::VocalSynthReady` handler: `device_id` の歌を描き終えた (`finished`) か、待つのをやめた。
    pub(crate) fn vocal_synth_ready(&mut self, device_id: u64, request: u64, finished: bool) {
        if request != self.cur.pipc.vocal_synth_request {
            return;
        }
        let gave_up = (!finished).then(|| self.unfinished_vocal_reason(device_id));
        if self.cur.pipc.pending_vocal_synth_export.contains(&device_id) {
            if let Some(reason) = gave_up {
                // 途中までの歌を焼かない。
                self.abort_vocal_synth_wait(reason);
                return;
            }
            self.cur.pipc.pending_vocal_synth_export.remove(&device_id);
            if self.cur.pipc.pending_vocal_synth_export.is_empty() {
                // 合成に掛かった時間を watchdog の 60 秒に食わせないため、ここで進捗時刻を打ち直す。
                let now = Some(std::time::Instant::now());
                if self.cur.loudness.phase.is_busy() {
                    self.cur.loudness.progress_at = now;
                } else {
                    self.cur.transport.export_progress_at = now;
                }
                self.send_plugin(PluginCommand::ReinitAllPlugins { project: Some(self.pk()) });
            }
            return;
        }
        // 同時 bounce は 1 件。合成待ち中に編集が入っていても、 住所が安定 id なので解決は
        // 「まだ在るか」 の確認だけで足りる。 **index へ落とし直さない** —
        // 落とすと `ClipKey` が index の住所を持つことになり、 合成中に
        // クリップが 1 つ増減しただけで bounce が別のクリップに当たる。
        if let Some(p) = self.cur.pipc.pending_vocal_synth_bounce.take() {
            let started = match gave_up {
                Some(reason) => Err(format!("Bounce: {reason}")),
                None => self.start_clip_bounce(p.target),
            };
            self.continue_bounce(started);
            // r.md #130: 合成待ちの間は書いた音で送っていた。render に進めなかったら移調込みへ戻す
            // (進んだなら焼いている間は書いた音のままなので差分キャッシュが何も送らない)。
            self.sync_vocal_metadata();
        }
    }

    /// 走っている **映像** 書き出し (in-process の render スレッド) に中断を伝える。
    /// engine 側の freewheel は `AudioCommand::CancelExport` の担当なので触らない。
    /// 終了シーケンスが全タブぶん呼ぶ (`docs/plan_project_tabs.md` §5.4)。
    pub(crate) fn cancel_inflight_video_export(&mut self) {
        if let Some(flag) = &self.cur.transport.export_cancel {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 子プロセス切断時に、進行中の bounce / 書き出しを畳む脱出口。中止したら `true`。
    ///
    /// bounce 進行中の crash では `BounceClipFxComplete` / `VocalSynthReady` が永遠に
    /// 来ない。pending を放置すると以後の bounce が全て「Bounce の実行中」で拒否され、
    /// audio 側は isolated song のまま残る。`abort_audio_export` と同型の脱出口
    /// (どちらの子の crash でも安全に解除できる)。
    ///
    /// r.md #75 の合成完了ゲート (`pending_vocal_synth_export`) も同じ理由で畳む。
    pub(crate) fn abort_inflight_renders_on_disconnect(&mut self) -> bool {
        // 読み込み待ちで預かった描画も畳む: plugin host が落ちると読み込みの帳簿ごと消え、この event の終わりに
        // (読み込みが空に見えて) 走り出してしまう。走っている描画を中止するのと同じ規則。
        let mut aborted = self.cur.transport.pending_render.take().is_some();
        aborted |= self.abort_bounce();
        // `J` (Glue) の焼き込みも同じ offline render を使う。 自前の後始末
        // (出力ファイルの削除 + bookend + engine song 復元) を持っているので、
        // pending を落とすだけでなくそちらへ委ねる。
        if self.cur.pipc.pending_glue_bake.is_some() {
            self.abort_glue_bake(
                "音声エンジンが切断されたため Glue の焼き込みを中止しました".into(),
            );
            aborted = true;
        }
        aborted
            | self.abort_vocal_synth_wait("子プロセスが切断されました")
    }

    /// 進捗オーバーレイの キャンセル / Esc (`AppEvent::CancelExport`)。読み込み待ちなら預かった書き出しを捨てるだけ、
    /// 映像フェーズは in-process の flag、音声フェーズは daw_audio への cancel。
    pub(crate) fn cancel_export(&mut self) {
        if self.cancel_pending_render(PendingRender::is_export) {
            return;
        }
        match self.cur.transport.export_stage {
            // 映像フェーズは daw_gui プロセス内の render thread。in-process の
            // atomic flag で次フレーム中断させる。
            Some(ExportStage::VideoRender { .. }) => {
                if let Some(flag) = &self.cur.transport.export_cancel {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    self.ui_ephemeral.status_message = "動画の書き出しをキャンセル中...".into();
                }
            }
            // 音声 freewheel は daw_audio プロセス。IPC で cancel を送り、
            // freewheel ループが次 buffer で中断 → `ExportWavComplete
            // { error: None, cancelled: true }` が返る (cancel は typed flag で
            // 伝わる)。標準 WAV export / video 前段のどちらでも有効。
            Some(ExportStage::AudioRender { .. }) => self.cancel_audio_render(),
            None => {}
        }
    }

    /// 音声 freewheel フェーズ (`AudioRender`) のキャンセル要求。
    ///
    /// 通常は daw_audio プロセスへ IPC で cancel を送り、freewheel ループが次 buffer で
    /// 中断 → `ExportWavComplete { error: None, cancelled: true }` が返る (cancel は
    /// typed flag で伝わる)。標準 WAV export / video 前段のどちらでも有効。
    ///
    /// ただし r.md #75 の **合成完了ゲート**で待っている間は daw_audio がまだ render を
    /// 始めていないので cancel が届かない。その段階ではゲートごと畳んで中止する。
    pub(crate) fn cancel_audio_render(&mut self) {
        if self.abort_vocal_synth_wait("キャンセル") {
            self.ui_ephemeral.status_message = "書き出しをキャンセルしました".into();
            return;
        }
        // plugin の再初期化を待っている間は `ExportWav` をまだ送っていないので、engine への cancel は効かない。
        // 再初期化の返事が来るまで画面はロックしたままにして、そこで畳む (先に解くと、次に始めた書き出しを
        // 古い返事が発火させてしまう)。
        self.cur.transport.export_cancel_requested = true;
        if self.cur.transport.pending_export.is_none() {
            self.send_audio(common::protocol::AudioCommand::CancelExport);
        }
        self.ui_ephemeral.status_message = "書き出しをキャンセル中...".into();
    }

    /// r.md #75: 書き出し / 解析の **合成完了ゲート**で待っている最中なら、それを畳んで
    /// 描画ごと中止する。畳んだら `true`、待っていなければ `false` (呼び出し側は
    /// 通常の中止手順へ進む)。
    ///
    /// この段階では daw_audio はまだ render を始めていないので、`AudioCommand::CancelExport`
    /// を送っても届かない — daw_audio は次の `ExportWav` 開始時に「前回の残り」として
    /// cancel flag を消すので、**待ちが明けたあと書き出しがそのまま完走してしまう**。
    /// 子プロセス切断 (`handle_child_disconnected`) とユーザーの Cancel/ESC の両方が
    /// ここを通る (待ちを畳む手順は 1 か所)。
    pub(crate) fn abort_vocal_synth_wait(&mut self, reason: &str) -> bool {
        if self.cur.pipc.pending_vocal_synth_export.is_empty() {
            return false;
        }
        if self.cur.loudness.phase.is_busy() {
            self.abort_loudness_analysis(format!("ラウドネス解析を中止しました: {reason}"));
            self.cur.loudness.error = Some(reason.into());
        } else {
            // `export_stage` は既に `AudioRender` なので、既存の脱出口がそのまま効く
            // (overlay / 入力 gate / temp WAV / SetRenderMode(Realtime) を畳む)。
            self.abort_audio_export(format!("書き出しを中止しました: {reason}"));
        }
        true
    }

    /// Phase 7 B4 Step E (2026-05-13): File → Export MIDI...
    /// `rfd` で .mid ファイル保存先を選択 → `midi_export::export_midi`
    /// で SMF1 書き出し。 audio engine への IPC 不要 (= GUI process 単独で
    /// `Song` snapshot を SMF に変換)。 失敗時は status_message に error。
    pub(crate) fn action_export_midi(&mut self) {
        let dialog = rfd::FileDialog::new().add_filter("MIDI", &["mid", "midi"]);
        self.spawn_file_dialog(dialog, FileDialogMode::Save, FileDialogKind::ExportMidi);
    }

    /// File menu → "Export Video..." (`docs/plan_video.md` P8)。
    /// **mp4 出力先を選ぶダイアログ 1 つだけ**。プロジェクト音声は temp WAV へ
    /// 自動レンダリング（daw_audio の freewheel）し、完了（`ExportWavComplete`）
    /// 後に video export して mux する（`action_export_mp4`）。旧仕様の「音声
    /// WAV を別途選ばせる 2 つ目のダイアログ」 は廃止。
    /// `range_beats` はレンジピッカーで確定した書き出し窓 (拍)。
    /// `None` = 全曲。
    pub(crate) fn action_open_export_mp4_dialog(
        &mut self,
        range_beats: Option<(f64, f64)>,
        opts: crate::state::transport::VideoExportOpts,
    ) {
        if self.refuse_render_while_another(ExportRangeKind::Mp4.name()) {
            return;
        }
        let ui = &mut self.ui_ephemeral;
        let Some(request) = ui.export_dialog.press((), &mut ui.status_message) else {
            return;
        };
        let default_name = self
            .cur.song_doc.file_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .map(|s| format!("{s}.mp4"))
            .unwrap_or_else(|| "untitled.mp4".into());
        let dialog = rfd::FileDialog::new()
            .add_filter("MP4 Video", &["mp4"])
            .set_file_name(&default_name)
            .set_title("動画の書き出し先");
        self.ui_ephemeral.status_message = "保存先を選択中...".into();
        self.spawn_file_dialog(
            dialog,
            FileDialogMode::Save,
            FileDialogKind::ExportMp4 { request, range_beats, opts },
        );
    }

    /// `ExportMp4PathChosen` で保存先が確定したときの video export 後段。 旧
    /// `action_open_export_mp4_dialog` が dialog の戻り値で同期に走らせていた
    /// 「音声を temp WAV へ自動レンダリング → 完了後に video export + mux」 を、
    /// dialog 別スレッド化に伴いここへ移設した。 `range_beats` は
    /// 書き出し窓 (拍)。 音声 temp WAV はこの窓に trim して書き、 video render も
    /// 同じ窓で回す (`PendingVideoExport::range_beats` 経由) ので A/V が揃う。
    /// plugin の読み込みか口パクの作り直しが残っていれば、済むのを待ってから始める (`PendingRender::Video`、待ちからの
    /// 再開もここ)。
    pub(crate) fn action_begin_export_mp4(
        &mut self,
        output_path: PathBuf,
        range_beats: Option<(f64, f64)>,
        opts: crate::state::transport::VideoExportOpts,
    ) {
        // audio engine が死んでいる (audio_tx=None) と前段の音声 render が
        // start できず ExportWavComplete が来ない → overlay 永久ロック。
        // 開始前にガードする（標準 WAV export と同じ防御）。
        if self.ipc.audio_tx.is_none() {
            self.ui_ephemeral.status_message =
                "音声エンジンが利用できないため動画の書き出しを開始できません".into();
            return;
        }
        if self.refuse_render_while_another(ExportRangeKind::Mp4.name()) {
            return;
        }
        // 先に、直前の編集を流す (止めると録音中のノートも閉じる)。口パクの見直しはそこで予約されるので、流す前に見ると、
        // 直したばかりの口を待たずに始めてしまう。
        self.stop();
        self.flush_song_sync();
        if self.video_export_must_wait() {
            return self.defer_render(PendingRender::Video { output_path, range_beats, opts });
        }
        let capture = if opts.screen { self.begin_editor_capture(range_beats, opts.framerate) } else { Ok(None) };
        let capture = match capture {
            Ok(capture) => capture,
            Err(e) => {
                self.ui_ephemeral.status_message = format!("画面の書き出しを開始できません: {e}");
                return;
            }
        };
        let temp_wav = std::env::temp_dir()
            .join(format!("{TEMP_WAV_PREFIX}{}.wav", std::process::id()));
        crate::editor_reel::remove_leftovers(TEMP_WAV_PREFIX);
        let lead = self.visualizer_lead_range(range_beats);
        // 音声 render 完了後に始める video render へ、 範囲と picker で選んだ
        // 出力解像度 / fps を per-export override として持ち越す。
        self.cur.transport.pending_video_export = Some(crate::state::transport::PendingVideoExport {
            path: output_path,
            range_beats,
            opts,
            rendering_lead: lead.is_some(),
            capture,
        });
        self.open_export_editors();
        self.cur.transport.export_temp_wav = Some(temp_wav.clone());
        // 前に中断した書き出しの残り (直前の音の記録など) を、この書き出しのものと取り違えない。
        self.remove_export_temp_wav();
        self.cur.transport.export_temp_wav = Some(temp_wav.clone());
        // 前段 = 音声 freewheel。daw_audio の `ExportWavProgress` で determinate
        // 進捗が来る（旧構造では indeterminate「音声レンダリング中」だった）。
        self.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });
        self.cur.transport.export_progress_at = Some(std::time::Instant::now());
        self.ui_ephemeral.status_message = "音声をレンダリング中...".into();
        // 音声も video と同じ窓 (拍) で freewheel render する。 `None` で全曲。
        // stop → reinit plugins → ExportWav (begin_wav_export 経由)。 video render が
        // `.modenv` sidecar を sample して modulation を再現するので、 ここだけ
        // sidecar を書く。
        match lead {
            Some(lead) => self.begin_wav_export(lead_wav(&temp_wav), Some(lead), WavExportKind::VideoLead),
            None => {
                let kind = self.main_render_kind();
                self.begin_wav_export(temp_wav, range_beats, kind);
            }
        }
    }

    /// 音声 freewheel フェーズ (`AudioRender`) を強制終了する。daw_audio が
    /// crash した (`handle_child_disconnected`) / hang して進捗も完了通知も来ない
    /// (`on_tick` watchdog) ときの脱出口。export_stage を None に戻して overlay /
    /// 入力 gate / 再生抑止を解除し、video 前段だった場合は後段に進まず全体中止
    /// (pending_video_export / temp WAV を破棄)、plugin を Realtime へ戻す。
    /// `reason` を status_message に出す。`AudioRender` 中でなければ no-op
    /// (= VideoRender は daw_gui 内なので audio 断の影響を受けない)。
    /// 実際に中止したら `true`、`AudioRender` 中でなく no-op なら `false` を返す。
    /// 呼び出し側 (`handle_child_disconnected`) が status 文言の組み立てに使う。
    pub(crate) fn abort_audio_export(&mut self, reason: String) -> bool {
        if !matches!(self.cur.transport.export_stage, Some(ExportStage::AudioRender { .. })) {
            return false;
        }
        self.cur.transport.export_stage = None;
        self.cur.transport.export_progress_at = None;
        self.cur.transport.pending_video_export = None;
        self.cur.pipc.pending_vocal_synth_export.clear();
        // 再初期化の返事が後から来ても、畳んだ書き出しを始めない。
        self.cur.transport.pending_export = None;
        self.cur.transport.export_cancel_requested = false;
        self.remove_export_temp_wav();
        // daw_audio がまだ生きている (= watchdog が slow render を hang と誤検出した
        // ケース等) 場合、freewheel を止めて export_running を落とさせる。落とさないと
        // CPAL callback が無音を書き続け「再生しても音が出ない」状態になる。crash 時は
        // 既に audio_tx=None なので send_audio は no-op (= 害なし)。
        self.send_audio(AudioCommand::CancelExport);
        // export 開始時に Offline へ切り替えた plugin を Realtime に戻す。plugin
        // host は daw_audio とは別プロセスなので audio 断でも生存している。
        self.send_plugin(PluginCommand::SetRenderMode(
            common::protocol::RenderMode::Realtime,
        ));
        self.ui_ephemeral.status_message = reason;
        true
    }

    /// native file dialog を **別スレッド** で開く共通処理。 dialog を
    /// GUI スレッドで同期に開くと、 dialog を閉じるまで event loop が
    /// 止まり、 描画も入力も固まる。 構築済み dialog (`rfd::FileDialog` は `Send`) を
    /// 専用スレッドへ move して開く。 結果は `FileDialogResult { kind,
    /// paths }` で GUI スレッドへ返し、 `handle_file_dialog_result` が振り分ける。
    pub(crate) fn spawn_file_dialog(
        &self,
        dialog: rfd::FileDialog,
        mode: FileDialogMode,
        kind: FileDialogKind,
    ) {
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            let paths: Vec<PathBuf> = match mode {
                FileDialogMode::Save => dialog.save_file().into_iter().collect(),
                FileDialogMode::PickFile => dialog.pick_file().into_iter().collect(),
                FileDialogMode::PickFiles => dialog.pick_files().unwrap_or_default(),
            };
            proxy.send(AppEvent::FileDialogResult { kind, paths });
        });
    }

    /// `FileDialogResult` を kind で振り分け、 旧 dialog action の後段ロジックを
    /// GUI スレッドで実行する。 `paths` 空 = キャンセル。
    pub(crate) fn handle_file_dialog_result(&mut self, kind: FileDialogKind, paths: Vec<PathBuf>) {
        match kind {
            FileDialogKind::OpenProject => {
                if let Some(path) = paths.into_iter().next() {
                    // `docs/plan_project_tabs.md` Q4: 新しいタブ (pristine なら置き換え)。
                    self.open_path_in_tab(path);
                }
            }
            FileDialogKind::ExportMp4 { request, range_beats, opts } => {
                let path = paths.into_iter().next();
                if self.ui_ephemeral.export_dialog.answer(request).is_none() {
                    if let Some(path) = path {
                        self.ui_ephemeral.status_message =
                            format!("前に開いた画面で選んだ保存先なので、書き出していません: {}", path.display());
                    }
                    return;
                }
                match path {
                    Some(output_path) => {
                        self.action_begin_export_mp4(output_path, range_beats, opts)
                    }
                    None => {
                        self.ui_ephemeral.status_message =
                            "動画の書き出しをキャンセルしました".into();
                    }
                }
            }
            FileDialogKind::ExportWav { range } => {
                if let Some(path) = paths.into_iter().next() {
                    self.export_wav_to(path, range);
                }
            }
            FileDialogKind::ExportMidi => {
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                match crate::midi_export::export_midi(self.cur.song_doc.song(), &path) {
                    Ok(()) => {
                        self.ui_ephemeral.status_message =
                            format!("MIDI 書き出し完了: {}", path.display());
                    }
                    Err(e) => {
                        self.ui_ephemeral.status_message = format!("MIDI 書き出し失敗: {e}");
                        tracing::error!(error = %e, path = %path.display(), "MIDI export failed");
                    }
                }
            }
            FileDialogKind::ImportAudio => {
                if !paths.is_empty() {
                    // dialog 経由は位置情報がないので NoHint (cursor track / playhead)。
                    self.action_import_audio(paths, ImportTrackTarget::NoHint, None);
                }
            }
            FileDialogKind::ImportVideo => {
                if !paths.is_empty() {
                    // dialog 経由は位置情報がないので NoHint (= 一番下に video + audio)。
                    self.action_import_video(paths, ImportTrackTarget::NoHint, None);
                }
            }
            FileDialogKind::ImportImage => {
                if !paths.is_empty() {
                    // dialog 経由は位置情報がないので NoHint (= 一番下に新規 track)。
                    self.action_import_image(paths, ImportTrackTarget::NoHint, None);
                }
            }
            FileDialogKind::ImportMidi => {
                if !paths.is_empty() {
                    // dialog 経由は位置情報がないので NoHint (= 一番下に新規 track、
                    // 開始位置は playhead)。
                    self.action_import_midi(paths, ImportTrackTarget::NoHint, None);
                }
            }
            FileDialogKind::AddAudioEvent {
                clip,
                position_in_clip_beats,
            } => {
                if let Some(path) = paths.into_iter().next() {
                    self.handle_event(AppEvent::AddAudioEventFromFile {
                        clip,
                        path,
                        position_in_clip_beats,
                    });
                }
            }
            // r.md #157: コード進行プリセット。
            FileDialogKind::SaveChordPreset { ids } => paths.first().into_iter().for_each(|p| self.save_chord_preset(p, &ids)),
            FileDialogKind::InsertChordPreset { at } => paths.first().into_iter().for_each(|p| self.insert_chord_preset(p, at)),
        }
    }

    /// Synchronous mp4 render (`docs/plan_video.md` P8). Blocks the
    /// GUI thread for the duration — typical 1-minute MV at 1080p30
    /// finishes in ~10s on a recent laptop (CPU NV12 conversion is
    /// the bottleneck). Surface progress / completion via
    /// `status_message`; failure surfaces the error there too.
    /// mp4 export を **background thread** で実行する。長尺 / 多レイヤーの
    /// project は 1 フレーム ~100ms（GPU readback + 動画デコード）で数十秒〜
    /// 数分かかるため、 GUI スレッド同期だと UI とファイルダイアログが固まる
    /// （= 旧挙動でハングと誤認されていた）。進捗は `ExportProgress`、完了は
    /// `ExportFinished` を `event_proxy` 経由で送り、 UI が進捗オーバーレイ +
    /// Cancel を出す。
    /// 音声の前段が終わった映像の書き出しの後段を始める: 画面ごと (runner が回す) か、映像トラックだけ
    /// (render スレッド) か。
    pub(crate) fn start_video_stage(
        &mut self,
        mut pending: crate::state::transport::PendingVideoExport,
        wav: Option<PathBuf>,
    ) {
        let opts = pending.opts;
        let editors = pending.capture.as_ref().map(|c| c.devices.clone()).unwrap_or_default();
        let reel = match pending.capture.take().map(crate::editor_reel::EditorCapture::finish).transpose() {
            Ok(reel) => reel,
            Err(e) => {
                self.remove_export_temp_wav();
                self.ui_ephemeral.status_message = format!("動画の書き出しに失敗: {e}");
                return;
            }
        };
        self.cur.transport.export_editors = editors;
        let missing_editors = reel.as_ref().and_then(|r| self.missing_editors_note(r));
        let note = missing_editors.unwrap_or_default() + &self.unsung_note(|_| true) + self.stale_mouth_note();
        self.cur.transport.export_note = Some(note);
        if opts.screen {
            self.begin_screen_export(pending.path, wav, pending.range_beats, opts, reel);
        } else {
            self.action_export_mp4(pending.path, wav, pending.range_beats, Some((opts.resolution, opts.framerate)));
        }
    }

    pub(crate) fn action_export_mp4(
        &mut self,
        output_path: PathBuf,
        audio_wav: Option<PathBuf>,
        range_beats: Option<(f64, f64)>,
        // picker で選んだ出力解像度 / fps の per-export override。
        // `None` ならプロジェクト値 (`Song.video_resolution` / `video_framerate`) を使う。
        dims: Option<((u32, u32), f32)>,
    ) {
        // 何らかの export が走っている間は再入を弾く。video 後段への chain は
        // `ExportWavComplete` ハンドラが先に `export_stage` を None に戻してから
        // 呼ぶので通る。
        if self.cur.transport.export_stage.is_some() {
            self.ui_ephemeral.status_message = "動画の書き出しを実行中です".into();
            return;
        }
        let project_dir = self
            .cur.song_doc.file_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let song = self.cur.song_doc.song().clone();
        let proxy = self.ipc.event_proxy.clone();
        // 進捗 / 完了は **書き出しを始めたタブ** へ返す (途中でタブを切り替えても
        // 別のタブに着弾しない)。
        let project = self.pk();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cur.transport.export_cancel = Some(cancel.clone());
        self.cur.transport.export_stage = Some(ExportStage::VideoRender { done: 0, total: 0 });
        self.ui_ephemeral.status_message = format!("動画の書き出しを開始: {}", output_path.display());
        std::thread::spawn(move || {
            // video の render 窓も拍範囲に合わせる (audio temp WAV は
            // 既に同じ窓に trim 済み → frame 0 で A/V が揃う)。
            // per-export override を分解 (None ならビルダーに None を渡し、
            // RenderConfig が resolved_* で song 値へフォールバックする)。
            let (override_res, override_fps) = match dims {
                Some((res, fps)) => (Some(res), Some(fps)),
                None => (None, None),
            };
            let cfg = crate::render_video::RenderConfig::new(&song, &output_path)
                .with_project_dir(project_dir.as_deref())
                .with_audio_wav(audio_wav.as_deref())
                .with_range_beats(range_beats)
                .with_output_resolution(override_res)
                .with_output_framerate(override_fps);
            // 進捗は 5 フレームごと（+ 開始 / 完了）に間引いて送る（毎フレーム
            // 送ると event queue を圧迫する）。
            let mut last_sent = 0u64;
            let mut on_progress = |done: u64, total: u64| {
                if done == 0 || done >= total || done.saturating_sub(last_sent) >= 5 {
                    last_sent = done;
                    proxy.send(AppEvent::ExportProgress { project, done, total });
                }
            };
            let result = crate::render_video::render_mp4_cancellable(
                &cfg,
                &cancel,
                &mut on_progress,
            )
            .map(|stats| stats.output_path);
            proxy.send(AppEvent::ExportFinished { project, result });
        });
    }

}
