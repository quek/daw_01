//! handler::tick — 再生 tick (playhead/meter) + bpm/timesig commit
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use common::protocol::{AudioCommand, PluginCommand};

impl AppData {
    // -------- Tick / metering ----------------------------------------------

    /// `stopped` = この Tick で engine が止まったのを観測した (`playing` の落ち際)。
    /// `AppEvent::Tick` (テレメトリスレッドが 33ms ごと、開いている全タブぶん送る)。
    /// r.md #51: engine が所有する状態をここで観測する。
    /// **`transport.is_playing` / `recording.live` を書くのはここだけ**
    /// (他所で立てると engine の実状態と食い違い、Rec 単独録音で
    /// プレイヘッド凍結・オートメーション未記録・曲末で止まらない、が一度に起きていた)。
    /// `docs/plan_project_tabs.md`: 背景タブの slot も届くので該当タブへ配る
    /// (タブの ▶ 表示 / 戻ったときの再生位置)。閉じたタブの分は捨てる。
    pub(crate) fn on_transport_tick(
        &mut self,
        project: common::protocol::ProjectKey,
        samples: u64,
        beat: f64,
        preroll: u64,
        playing: bool,
        recording_live: bool,
    ) {
        let front = self.cur.key;
        self.with_project(project, |app| {
            app.cur.transport.preroll_remaining = preroll;
            app.cur.recording.live = recording_live;
            if playing && app.cur.recording.requested {
                app.sync_recorded_rows();
            }
            let stopped = app.cur.transport.is_playing && !playing;
            let started = playing && !app.cur.transport.is_playing;
            app.cur.transport.is_playing = playing;
            if started && app.cur.key == front {
                app.realign_browser_preview();
            }
            app.on_tick(samples, beat, stopped);
            if stopped {
                // 手動停止・曲末 auto-stop・書き出し・パニックのどれで止まっても
                // ここへ収束する (録音セッションのクローズ)。
                app.on_transport_stopped();
            }
        });
    }

    /// r.md #138: ピアノロールが鍵盤の名前を引く音源が替わった (開いた / 別トラックのクリップを
    /// 選んだ) ときに、plugin host へ名前の取り直しを頼む。通知せずに名前を変える plugin
    /// (MDrummer はキットを替えても何も通知しない) の、エディタ窓を閉じたまま起きた変更を拾う。
    pub(crate) fn refresh_key_names_on_show(&mut self) {
        // クリップのタブは Automation Editor / Audio Editor / Piano Roll のどれかを描く
        // (`view::editor_panel::draw` と同じ順)。ピアノロールが見えているときだけ「出している」。
        let piano_roll_shown = self.cur.view.look.panels.clip_editor_shown()
            && self.cur.peph.audio_editor_clip.is_none()
            && self.automation_editor_target().is_none();
        let shown = piano_roll_shown
            .then(|| self.pianoroll_target_clip())
            .flatten()
            .and_then(|clip| crate::widgets::piano_roll::view_build::key_names_device(self, clip.track_id));
        if shown == self.cur.pipc.key_names_shown_device {
            return;
        }
        self.cur.pipc.key_names_shown_device = shown;
        if let Some(device_id) = shown {
            self.send_plugin(PluginCommand::RefreshKeyNames { device: self.dev(device_id) });
        }
    }

    /// `playhead_beat` は engine が publish した `playhead_samples` の位置の拍 (r.md #147)。
    pub(crate) fn on_tick(&mut self, playhead_samples: u64, playhead_beat: f64, stopped: bool) {
        // r.md #67: カーソルキーの音程変更で鳴らした試聴音を期限で消音する
        // (鍵盤レーンの held preview と違い、 離すイベントが無いので時間で切る)。
        self.expire_nudge_audition(false);
        self.release_orphaned_drag_audition();
        // r.md #157: コードの試聴の期限 / オーディオのコード検出の回収と自動発注。
        self.chord_tools_tick();
        // Global Sampler / MIDI Capture: 試聴の期限と古いノートの回収。
        self.sampler_housekeeping();
        self.listen_to_samples_when_idle();
        // 値だけを出すプラグインに補った gesture は、離した通知が来ないのでボタンを離したら閉じる。
        if !self.cur.pipc.inferred_plugin_gestures.is_empty() && !crate::os_file_drag::primary_button_down() {
            self.close_inferred_plugin_gestures();
        }
        self.refresh_key_names_on_show();
        // r.md #156: オーディオ入力の録音中の帯をプレイヘッドまで伸ばす。
        self.audio_rec_tick(playhead_beat);

        // パニックの遅延 reinit を発火する。 master の declick フェード
        // アウトが終わった頃 (`PANIC_REINIT_DELAY` 経過) に `ReinitAllPlugins` を
        // 送ることで、 plugin を mix から外す detach が master ミュート後に起き、
        // 段差クリック (「ビープ」) を出さずに reverb tail / 全 plugin 状態をクリア
        // する (`Self::panic` 参照)。
        if let Some(due) = self.cur.transport.panic_reinit_due
            && due.elapsed() >= PANIC_REINIT_DELAY
        {
            self.cur.transport.panic_reinit_due = None;
            self.send_plugin(PluginCommand::ReinitAllPlugins { project: None, request: 0 });
        }

        // Export watchdog: daw_audio が crash でなく hang した場合 (進捗 heartbeat も
        // 完了通知も止まる) は ChildDisconnected も発火しないので overlay + 入力 gate
        // が永久に残る。一定時間進捗が来なければ強制終了して脱出口を確保する。
        // daw_audio は render 中 250ms ごとに heartbeat を送るので、無進捗が
        // この閾値を超えるのは実質 hang のみ (長尺 render での誤発火は無い)。
        // VideoRender は daw_gui 内で必ず ExportFinished を返すので対象外。
        const EXPORT_WATCHDOG: std::time::Duration = std::time::Duration::from_secs(60);
        if matches!(self.cur.transport.export_stage, Some(ExportStage::AudioRender { .. }))
            // r.md #75: 合成完了ゲートで待っている間は daw_audio がまだ render を
            // 始めていないので、この watchdog の対象外。待ち自体は plugin host 側の
            // 停滞判定 (SYNTH_STALL_TIMEOUT) で必ず終わる。これを入れないと、
            // キャッシュが冷たい長い曲で合成が 60 秒を超えた瞬間に
            // 「音声エンジンが応答しないため書き出しを中止しました」になる。
            && self.cur.pipc.pending_vocal_synth_export.is_empty()
            && let Some(since) = self.cur.transport.export_progress_at
            && since.elapsed() > EXPORT_WATCHDOG
        {
            tracing::error!(
                elapsed_s = since.elapsed().as_secs(),
                "offline WAV render stalled past watchdog timeout; aborting export"
            );
            self.abort_audio_export(
                "音声エンジンが応答しないため書き出しを中止しました".into(),
            );
        }

        // r.md #54: ラウドネス解析の watchdog。書き出しと同じ理由 (hang しても
        // ChildDisconnected は来ない) で、進捗が止まったら窓と入力 gate を解放する。
        // プラグイン再初期化待ち (`AwaitingReinit`) も対象 — plugin_host が hang して
        // `PluginsReinitDone` が来ないと、走査を始める前の段階で固まるため。歌の合成を
        // 待っている間は、書き出しと同じく対象外。
        if self.cur.loudness.phase.is_busy()
            && self.cur.pipc.pending_vocal_synth_export.is_empty()
            && let Some(since) = self.cur.loudness.progress_at
            && since.elapsed()
                > std::time::Duration::from_secs(crate::handler::loudness::LOUDNESS_WATCHDOG_SECS)
        {
            tracing::error!(
                elapsed_s = since.elapsed().as_secs(),
                phase = ?self.cur.loudness.phase,
                "loudness analysis stalled past watchdog timeout; aborting"
            );
            // `abort_loudness_analysis` は engine へ `CancelExport` を送る。
            // 送らないと `export_running` が立ちっぱなしになり、CPAL が無音を
            // 書き続けて「再生しても音が出ない」+ 以後の書き出しが全部弾かれる。
            self.abort_loudness_analysis(
                "音声エンジンが応答しないため解析を中止しました".into(),
            );
            self.cur.loudness.error =
                Some("音声エンジンが応答しないため解析を中止しました".into());
        }
        // plugin host が crash でなく hang した場合 (プロセス・パイプは
        // 生存のまま state_save 等で停止) は ChildDisconnected も発火せず、
        // RequestAllStates の応答が永久に来ない。 すると pending_state_queue が
        // drain せず保存 / New / Open / Open Recent / 終了(✕) が恒久ロックする
        // (#63 のダーティーガードが round-trip 完了を待つため)。 export watchdog と
        // 同型に、 一定時間応答が無ければ round-trip を破棄して脱出口を作る。
        let now = std::time::Instant::now();
        self.poll_state_roundtrip_watchdog(now);
        self.refresh_answer_wait(now);
        // r.md #147: 拍は engine が描画に使った値をそのまま出す。ここで sample を `song.bpm` の定数換算で
        // 拍に直していたので、テンポカーブのある曲では実際の位置から離れていき、再生中にテンポを
        // 変えると (engine に届く前の数 tick と先読みの遅れの間、新しいテンポで古い sample を読んで)
        // 再生位置が跳んでいた。
        let next_beat = (playhead_samples != common::audio_bridge::PLAYHEAD_UNSET
            && playhead_beat.is_finite())
        .then_some(playhead_beat);
        // r.md #51: 曲末の auto-stop は **engine だけ**が判定する
        // (`daw_audio/src/engine.rs` の `reached_transport_end`)。 GUI 側にも同じ述語を
        // 複製していたが、engine 側は録音中に抑止する / GUI 側は抑止しない、の
        // ように片方だけ条件が増えた瞬間に「音は止まったのに録音は続く」
        // 「録音が始まった瞬間に止まる」という食い違いになる。 GUI は Tick で
        // 運ばれてくる `playing` の落ち際を観測して `on_transport_stopped` を
        // 走らせるだけにする (= 手動停止と同じ合流点)。
        //
        // 再生中と **止まった瞬間の Tick** だけ playhead を反映する。 止まった瞬間の
        // Tick が運ぶ位置は engine が凍らせたカーソルそのもの (r.md #121: 停止位置に
        // 留める) で、 直前の再生中 Tick より最大 1 tick ぶん正確。 それ以降の停止中は
        // GUI 側 playhead が権威 (ruler seek / engine respawn 後の据え置き)。 停止中の
        // Tick を無視しないと、 seek の後に IPC キューへ残っていた in-flight Tick が
        // 後着で playhead を打ち消す。
        if (self.cur.transport.is_playing || stopped) && next_beat != self.cur.transport.playhead_beat {
            self.cur.transport.playhead_beat = next_beat;
        }

        // r.md #75: 合成中の VOICEVOX device に「いまここを再生している」を伝える。
        // 再合成はトリガしない (`SetVocalSynthPriority` は順序ヒント専用)。1 拍動くまでは
        // 送らない = トランスポート中でも IPC は数 Hz 以下に収まる。停止 / seek で
        // playhead が動いたときも同じ経路で届く (停止中は GUI 側が権威)。
        self.send_vocal_synth_priority_if_moved();

        // 再生追従スクロール (Alt+F で off/scroll/page)。 playhead 反映直後に、アレンジと
        // エディタの段のクリップのエディタの view を動かす (`handler::view_follow`)。
        self.follow_playhead();

        if let Some(playhead) = self.cur.transport.playhead_beat {
            self.record_automation_tick(playhead);
        }

        // the plugin editor's ✕ is now handled inside the
        // plugin-host process, which tears the GUI down and
        // sends `SlotGuiClosed` back. daw_gui no longer polls a local
        // close flag here.

        // r.md #50: マスターメーターの減衰はここに無い。規格準拠の弾道
        // (VU 2 次系 / dB 直線のピーク落下 / ピーク保持) はテレメトリスレッドの
        // `MasterAnalyzer` が持ち、`MasterMeterTick` で完成した表示値だけが届く。
    }

    /// 曲の基本のテンポを変える ([`common::model::Song::set_bpm`]: Raw の音声クリップは秒で固定、r.md #7)。 呼び出し元は
    /// scrub-drag (`SetSongBpmFromScrub`) と MIDI CC (`SongTempo` binding) の hot path。
    ///
    /// Raw のクリップが変わったら、`edit_song` の epoch bump を runner の frame flush (`flush_song_sync`) が 1 frame 1 回の
    /// `LoadSong` へ束ねて送る (source 不変なので decode 再利用で軽い)。 変わらなければ軽い `SetSongBpm` だけを送る。
    pub(crate) fn set_song_bpm(&mut self, bpm: f32) {
        // `None` = 編集を断られた (書き出し中)。engine にも送らない。
        if self.edit_song(|song| song.set_bpm(bpm)) == Some(false) {
            self.send_audio(AudioCommand::SetSongBpm { project: self.pk(), bpm });
        }
    }

    /// time_sig denominator dropdown で選択された値を反映。 2/4/8/16 以外は無視。
    pub(crate) fn set_song_time_sig_denominator(&mut self, den: u8) {
        if !matches!(den, 2 | 4 | 8 | 16) {
            tracing::warn!(den, "ignoring invalid time_sig denominator");
            return;
        }
        if self.cur.song_doc.song().time_sig.1 != den {
            self.edit_song(|song| song.time_sig.1 = den);
        }
    }
}
