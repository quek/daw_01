//! handler::activity — r.md #49 のアイドル省電力判定。
//!
//! daw_gui の責務は **「アプリの窓がアクティブか」という事実の SSoT** であって、
//! オーディオを止めてよいかの判断ではない。後者は daw_audio が持つ (再生中 /
//! count-in / 書き出し中 / 出力が無音か、を engine だけが知っているため)。

use common::meter::linear_to_norm;
use common::protocol::AudioCommand;

use crate::state::*;

/// メーターの量子化ステップ。バー高さは 100px 前後なので 1/1024 は確実に
/// サブピクセル = 「見た目が変わらない差」。
pub(crate) const METER_STEPS: f32 = 1024.0;

/// `f32` を `steps` 分解能の整数へ落として指紋に混ぜられる形にする。
/// NaN / 非有限は 1 つの固定値に畳む (指紋の目的は等値比較だけ)。
pub(crate) fn quantize(v: f32, steps: f32) -> u64 {
    if !v.is_finite() {
        return u64::MAX;
    }
    // i64 経由で負値 (pan / 変調スカラー) も潰さずに表現する。
    ((v * steps).round() as i64) as u64
}

impl AppData {
    /// 進捗を見せている最中か。裏に回しても画面を止めない条件。
    ///
    /// 「時間のかかる処理の進捗は動き続ける」という決定 (docs/plan_idle_power.md §0)
    /// に対応する。ここに挙げるのは **画面に進捗が出るもの**だけ — 出ないものを
    /// 足すと、見えない何かのために永久に省電力へ入らなくなる。
    #[must_use]
    pub fn app_busy(&self, now: std::time::Instant) -> bool {
        self.cur.transport.export_stage.is_some()
            || self.cur.transport.pending_video_export.is_some()
            // r.md #54: 解析中はレポート窓に進捗バーと伸びるグラフが出ている。
            || self.cur.loudness.phase.is_busy()
            || self.ipc.is_rescanning
            || self.voicevox_animating(now)
            // r.md #61: 終了処理中は「プラグインを解放しています… (N 秒)」の
            // 経過表示が動いている。窓が非アクティブなまま終了する経路
            // (OS のサインアウト / プラグインエディタにフォーカスがある状態の
            // Ctrl+Q) でも表示が凍らないよう、他の進捗表示と同じ扱いにする。
            || self.shutdown.is_draining()
            // r.md #157: オーディオのコード検出中は status に「コードを検出中…」が出ていて、終わったら帯に
            // 置く (回収は on_tick)。
            || !self.cur.chord_tools.detect_jobs.is_empty()
            // 固まったプラグインの答えを待つ残りの秒数が出ている。
            || self.cur.pipc.answer_wait.is_some()
    }

    /// transport が走っているか (再生 or 録音)。
    ///
    /// r.md #51 以降、`transport.is_playing` は engine の観測値なので、録音を
    /// 別に見る必要は無い (録音は必ず transport の上で走る)。count-in 中も
    /// engine は playing なのでここに含まれる。
    #[must_use]
    pub fn transport_rolling(&self) -> bool {
        // `docs/plan_project_tabs.md` Q1: 背景タブも鳴り続けるので、**どれか 1 つでも**
        // 走っていれば転がっている。アクティブなタブだけ見ると、裏で鳴らしながら
        // 窓を非アクティブにした瞬間に描画が止まって画面が凍る。
        self.cur.transport.is_playing || self.tabs.parked.iter().any(|p| p.transport.is_playing)
    }

    /// 画面を描き続けるべきか。
    ///
    /// **再生 / 録音中は、非アクティブでも描き続ける**。r.md #49 の条件は
    /// 「再生停止中 **かつ** ウインドウがアクティブでない」であって、アクティブ判定
    /// だけで止めてよいとは書かれていない。裏で再生しながら別ウィンドウで作業する
    /// (歌詞を見る / 譜面を追う) のは普通の使い方で、そこで画面が凍ると壊れて見える。
    ///
    /// 実際、これを落として「再生中なのに 27 秒間 1 フレームも描かれない」状態を
    /// 作ってしまった (2026-08-15 実機検証)。
    ///
    /// transport が走っている間は `on_tick` に同居する曲末の自動停止判定・
    /// オートメーション録音の点打ち (1/64 拍の間引き)・再生追従スクロールも
    /// 動き続ける必要があるので、描画条件と tick レートの条件はここで一致する。
    #[must_use]
    pub fn should_keep_rendering(&self, now: std::time::Instant) -> bool {
        crate::state::activity::should_keep_rendering(
            self.activity.app_windows_active(),
            self.app_busy(now),
            self.transport_rolling(),
        )
    }

    /// r.md #49: tick 系イベント (`Tick` / `ModScalarsTick` / `TrackPeaksTick` /
    /// `MetricsTick` / `SystemMetricsTick`) が **画面に出る値**を変えたかを判定する
    /// ための指紋。`handle_event` の前後で比較し、変わったときだけ再描画する。
    ///
    /// 再描画判定を「イベントの種類」ではなく「値の変化」で行うのは、tick が
    /// 毎秒 30 回届くのに中身が同じ (停止中は playhead も peak も動かない) ためで、
    /// 従来はこれで無条件に 30fps 描き続けていた。
    ///
    /// **表示解像度で量子化する**のが要点。生の f32 を比べると:
    /// - メーターの release は `prev * 0.85` の指数減衰で **厳密には 0 にならない**
    ///   (`common::meter::update_peak`) ため、永久に「変化あり」になる。dB 経由で
    ///   正規化すると -60dB 未満が 0.0 に張り付いて必ず収束する
    /// - DSP load の EMA は毎 tick 揺れるが、ステータスバーの表示は整数パーセント
    ///   (`view::status_bar` の `{:>3.0}%`) なので、その粒度より細かい差は
    ///   「画面が変わっていない」
    ///
    /// tick 以外の event はここを通さず**従来どおり無条件で再描画**する。判定対象を
    /// 5 つに閉じ込めることで、残り数百の variant に「立て忘れ = 画面が固まる」
    /// という新しい失敗モードを持ち込まない。
    #[must_use]
    pub fn tick_visual_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        };
        // Song が変わったら (= automation 録音が点を打った等) 無条件に再描画。
        mix(self.cur.song_doc.edit_epoch());
        // 補った plugin の gesture は Tick で閉じる (本物と違い、閉じたことを知らせる event が無い)。
        mix(self.cur.pipc.inferred_plugin_gestures.len() as u64);
        // 録音の終わりを待っていた「閉じる / 終了」は、Tick で確認を出す。
        mix(u64::from(self.ui_ephemeral.dirty_guard.is_some()));
        mix(self.cur.pipc.answer_wait.as_ref().map_or(u64::MAX, |wait| wait.seconds));
        // playhead / スクロールは丸めずに比べる。どちらも動くのは再生中か操作したときだけなので
        // 丸めて得をする場面が無く、拍の刻みで丸めるとサンプル単位まで拡大したときに数百 px の
        // 動きを見落とす。
        mix(self.cur.transport.playhead_beat.map_or(u64::MAX, |b| b.to_bits()));
        mix(self.cur.view.look.arrange_scroll_beat.to_bits());
        // r.md #50: マスターパネルの全メーター (ピーク / VU / ラウドネス /
        // スペクトラム / オシロ / ゴニオ) は解析器が 1 つのダイジェストに畳んで
        // よこす。解析器側で表示解像度に量子化してあるので、無音になれば必ず
        // 収束する = ここで再描画が止まる。
        mix(self.cur.transport.live.master_meter.visual_digest);
        // r.md #129: EQ Par のスペクトラムも同じ作法 (ポーラが表示解像度で量子化したダイジェスト)。
        mix(self.cur.transport.live.device_spectra_digest);
        mix(self.cur.transport.live.fm4_ticks);
        // トラックメーターは linear なので dB 経由で正規化してから量子化する
        // (そのまま量子化すると指数減衰が 0 に収束せず永久に描き続ける)。
        for (l, r) in &self.cur.transport.live.track_peak_display {
            mix(quantize(linear_to_norm(*l), METER_STEPS));
            mix(quantize(linear_to_norm(*r), METER_STEPS));
        }
        // 内蔵 device の GR と master Limiter の GR も動く表示なので digest に混ぜる (混ぜないと
        // コンプだけが動いている間に再描画が止まり、メーターが凍る)。0 に収束するよう表示レンジで
        // 正規化してから量子化する。
        let gr_norm = |gr: f32| quantize((gr / common::model::GR_METER_RANGE_DB).clamp(0.0, 1.0), METER_STEPS);
        for (id, gr) in self.cur.transport.live.native_gr.iter() {
            mix(id);
            mix(gr_norm(gr));
        }
        // フィルタの動きは図が見えている device だけ (LFO は停止中も回るので、隠れたぶんで描き直し続けない)。
        let motion = &self.cur.transport.live.filter_motion;
        let shown = if motion.is_empty() { Vec::new() } else { self.wanted_device_scopes() };
        for (id, motion) in motion.iter().filter(|(id, _)| shown.contains(id)) {
            mix(*id);
            for m in motion {
                mix(quantize(0.5 + 0.5 * m.clamp(-1.0, 1.0), 512.0));
            }
        }
        mix(gr_norm(self.cur.transport.live.master_limiter_gr));
        // r.md #117: 鳴っているボイス (変調ラックの per-voice カーソル)。 停止中でも
        // プレビュー note で増減するので、 起点をそのまま混ぜる (収束する値)。
        for (track, v) in &self.cur.transport.live.track_voices {
            mix(*track as u64);
            mix(v.on_beat.to_bits());
            mix(v.off_secs.map_or(0, f64::to_bits));
        }
        // 変調スカラーは画像 / グループ / 映像効果の見た目を直接動かすので細かく見る。
        for v in self.cur.transport.live.mod_plane.values() {
            mix(quantize(*v, 4096.0));
        }
        // リソースモニターの表示粒度 = 整数パーセント。
        let m = &self.ipc.metrics;
        mix(quantize(m.dsp_load_peak * 100.0, 1.0));
        mix(quantize(m.system_cpu, 1.0));
        mix(quantize(m.fps, 1.0));
        mix(m.xrun_count);
        mix(u64::from(m.buffer_frames));
        mix(u64::from(m.sample_rate));
        // watchdog が発火すると status_message / export 表示 / 録音状態が変わる。
        mix(self.ui_ephemeral.status_message.len() as u64);
        mix(u64::from(self.cur.transport.export_stage.is_some()));
        // r.md #54: 解析の進捗バーと曲線は 250ms ごとに更新される。走査済み
        // フレーム数を混ぜて、進んだフレームだけ描き直す。
        mix(u64::from(self.cur.loudness.phase.is_busy()));
        mix(
            self.cur.loudness
                .report
                .as_ref()
                .map_or(0, |r| r.done_frames ^ u64::from(r.complete)),
        );
        // Rec ボタンの表示は「要求」「実際に録っているか」「count-in 中か」で変わる。
        // count-in の残量は **有無だけ**混ぜる — 生の残量を混ぜると、画面に出ない
        // 数値が毎 tick 変わるだけで count-in 中ずっと 30fps 描き直すことになる
        // (表示解像度で量子化する、というこの関数の原則どおり)。
        mix(u64::from(self.cur.recording.requested));
        mix(u64::from(self.cur.recording.live));
        mix(u64::from(self.cur.transport.preroll_remaining > 0));
        mix(u64::from(self.cur.transport.is_playing));
        // r.md #87: ランチャーの走行状態 (`LauncherRowsTick`)。停止中は行が動かない
        // ので収束する。進捗はセルの幅 (数百 px) より細かく見ても意味が無い。
        for (key, row) in &self.cur.launcher.running {
            mix(*key);
            mix(u64::from(row.state));
            mix(u64::from(row.playing_clip_id));
            mix(u64::from(row.queued_clip_id));
            mix(quantize(row.progress, 1024.0));
            mix(row.launch_beat.to_bits());
        }
        // Global Sampler / MIDI Capture タブ: 見えているときだけ時間軸の進みを混ぜる。
        // 閉じていれば `Sampler(Tick)` は画面を変えないので描き直さない。
        let panels = self.cur.view.look.panels;
        match panels.editor_open.then_some(panels.editor_tab) {
            Some(common::model::EditorTab::Sampler) => {
                // 波形は 1 バケツ (`BUCKET_FRAMES`) 単位でしか変わらない。
                mix(self.sampler.write_frames / crate::state::sampler::BUCKET_FRAMES);
                mix(self.sampler.segments.len() as u64);
            }
            Some(common::model::EditorTab::MidiCapture) => {
                // 帯は wall-clock で流れる (`midi_capture_tab` が `wall_clock_ns()` を
                // 引く)。tick 周期 (33ms) で量子化した時刻を混ぜて、開いている間だけ
                // 毎 tick 描き直す。
                mix(crate::state::sampler::wall_clock_ns() / 33_000_000);
            }
            _ => {}
        }
        h
    }

    /// アクティブ状態が変わっていたら daw_audio へ報告する。
    ///
    /// 変化時のみ送る (毎フレーム送ると focus が動かない限り無意味な IPC が流れる)。
    /// **`app_busy` は含めない** — 書き出し中は engine 側が `export_running` で
    /// park しないし、VOICEVOX 合成やプラグイン検索は音を必要としないので、
    /// 「窓がアクティブか」という事実だけを渡すのが正しい分界。
    pub fn sync_app_active_with_audio(&mut self) {
        let active = self.activity.app_windows_active();
        if self.activity.last_sent_app_active == Some(active) {
            return;
        }
        self.activity.last_sent_app_active = Some(active);
        self.send_audio(AudioCommand::SetAppActive(active));
    }

    /// 出力の先読みの設定を daw_audio へ送る。起動時と daw_audio の再起動後 (新しいプロセスは既定値から
    /// 始まるので必ず送り直す) と、設定を変えたとき。
    pub(crate) fn send_render_ahead(&mut self) {
        self.send_audio(AudioCommand::SetRenderAhead(self.ui_prefs.render_ahead));
    }

    /// 設定窓のチェックボックス: 先読みの on / off を永続して送る。
    pub(crate) fn set_render_ahead(&mut self, on: bool) {
        if self.ui_prefs.render_ahead == on {
            return;
        }
        self.ui_prefs.render_ahead = on;
        self.persist_app_config();
        self.send_render_ahead();
    }
}
