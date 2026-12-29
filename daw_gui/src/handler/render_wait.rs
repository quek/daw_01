//! handler::render_wait — オフライン描画 (WAV / Video 書き出し・ラウドネス解析・Bounce・Glue) を **plugin の読み込みが
//! 全部確定し、plugin state の往復も済んでから** 始める門と、待ちで預かった要求 (再生の A7 を含む) を出す唯一の口。
//! 動画は、口パクの作り直しも済んでから始める ([`AppData::lipsync_pending`]) — 書き出しの間は曲に書けないので、先に
//! 始めると直す前の口が焼かれる。何を待っているかは [`AppData::render_wait`] 1 つが決める。
//!
//! 読み込み中の plugin は engine で鳴らない (トラックごとグラフから外れるか素通し、r.md #131) ので、そのまま焼くと
//! その plugin の音が入らない。しかも書き出し / 解析の間は読み込み応答を捨てる (`AppData::handle_event`
//! の block-list)。ユーザーの意図は「焼きたい」なので、断らずに **確定 (成功 / 失敗) を待ってから始める** — 再生の
//! A7 が読み込みを待ってから走り出すのと同じ規則。待っている間はまだ何も始めていない (engine も host も占有しない)
//! ので、読み込み応答はそのまま受け、Song も凍らせない。

use common::model::played_plugin_ids;
use common::protocol::{ProjectKey, RenderScope};

use crate::app_types::LOST_PLUGIN_RECOVERY;
use crate::state::*;

/// オフライン描画の開始を待たせているもの。
enum RenderWait {
    /// plugin の読み込み (残りの数)。
    PluginLoads(usize),
    /// plugin state の往復。
    PluginState,
    /// 漢字の読み。届くまで、その漢字から先は歌わない。
    Readings,
    /// 口パクの作り直し (歌声の合成を待っている間を含む)。
    Lipsync,
}

impl AppData {
    /// plugin の読み込みが 1 つでも応答待ちか (再生の A7 と、オフライン描画が待つかの片方)。
    #[must_use]
    pub(crate) fn plugin_loads_pending(&self) -> bool {
        !self.cur.pipc.pending_plugin_loads.is_empty()
    }

    /// 応答待ちの plugin の読み込みの数 (全タブ)。host は 1 つずつ順に読み込むので、別のタブの読み込みが残ったまま
    /// 描画を始めると、その前の plugin の初期化が後ろに並び、engine が無音のまま待つ。
    fn plugin_loads_left(&self) -> usize {
        let parked = self.tabs.parked.iter().map(|p| p.pipc.pending_plugin_loads.len());
        self.cur.pipc.pending_plugin_loads.len() + parked.sum::<usize>()
    }

    /// オフライン描画を今は始められない理由。plugin の読み込み待ち (全タブ) に加えて、**plugin state の往復 (保存 / deferred
    /// edit / 履歴ジャンプ / コピー / autosave …) の応答待ち**も待つ — 書き出し / 解析の間はその応答を捨てる
    /// (`handle_event` の block-list) ので、往復の途中で走り出すと往復が終われず、watchdog が「プラグインが応答しない」
    /// として保存を中止する (Save の直後に解析を始めると起きていた)。往復は通常 1 秒未満で、host が詰まっても watchdog
    /// (30 秒) が畳むので、待ちは必ず終わる。漢字の読みと、`video` なら口パクも待つ。エンジンにつながらなければ約 1 分で諦めるので、
    /// これも必ず終わる。
    fn render_wait(&self, video: bool) -> Option<RenderWait> {
        let pipc = &self.cur.pipc;
        let loads = self.plugin_loads_left();
        if loads > 0 {
            Some(RenderWait::PluginLoads(loads))
        } else if !pipc.pending_state_queue.is_empty() {
            Some(RenderWait::PluginState)
        } else if self.voicevox.lyric_readings_asked() > 0 {
            Some(RenderWait::Readings)
        } else if video && self.lipsync_pending() {
            Some(RenderWait::Lipsync)
        } else {
            None
        }
    }

    /// 音のオフライン描画を今は始めず、[`Self::defer_render`] で預けるか。
    #[must_use]
    pub(crate) fn offline_render_must_wait(&self) -> bool {
        self.render_wait(false).is_some()
    }

    /// 動画の書き出しを今は始めず、[`Self::defer_render`] で預けるか。
    #[must_use]
    pub(crate) fn video_export_must_wait(&self) -> bool {
        self.render_wait(true).is_some()
    }

    /// 預かっている描画が待っているもの。
    fn pending_render_wait(&self) -> Option<RenderWait> {
        self.render_wait(matches!(self.cur.transport.pending_render, Some(PendingRender::Video { .. })))
    }

    /// 預かっている描画の待機表示 (書き出しのオーバーレイ / 解析のレポート窓 / Bounce・Glue のステータスバー共通)。
    #[must_use]
    pub fn render_wait_label(&self) -> String {
        match self.pending_render_wait() {
            Some(RenderWait::PluginLoads(left)) => format!("プラグインの読み込みを待っています... (残 {left})"),
            Some(RenderWait::PluginState) => "プラグインの状態の取得を待っています...".into(),
            Some(RenderWait::Readings) => "漢字の読みを待っています...".into(),
            Some(RenderWait::Lipsync) if self.voicevox_engine_unreachable(self.ui_ephemeral.frame_now) => {
                "VOICEVOX エンジンの応答を待っています...".into()
            }
            Some(RenderWait::Lipsync) => "歌声の合成と口パクの作り直しを待っています...".into(),
            None => "準備中...".into(),
        }
    }

    /// 預かっている理由の短い形 (別の描画を断るときの status 用)。
    fn render_wait_reason(&self) -> &'static str {
        match self.pending_render_wait() {
            Some(RenderWait::PluginLoads(_)) => "プラグイン読み込み中",
            Some(RenderWait::PluginState) => "プラグインの状態の取得中",
            Some(RenderWait::Readings) => "漢字の読みの取得中",
            Some(RenderWait::Lipsync) => "口パクの作り直し中",
            None => "準備中",
        }
    }

    /// 待つもの ([`Self::render_wait`]) が無くなるまで `render` の開始を預かる。入口は自分の検査を済ませてから、待つものが
    /// あるときだけこれを呼んで return する。
    ///
    /// 書き出し / 解析 ([`PendingRender::blocks_screen`]) は押した時点で始まっている扱い — 走り出すときと同じく再生を
    /// 止め、読み込み待ちで預かった再生 (A7) も捨てる (`stop` が捨てる。残すと読み込み後に走り出し、直後に描画の開始が
    /// 止めることになる)。待っている間の見え方は、書き出しは進捗オーバーレイ、解析はレポート窓、Bounce / Glue は
    /// ステータスバーが同じ状態から出す。
    pub(crate) fn defer_render(&mut self, render: PendingRender) {
        if render.blocks_screen() {
            self.stop();
        }
        tracing::info!(
            render = render.name(),
            remaining = self.plugin_loads_left(),
            state_requests = self.cur.pipc.pending_state_queue.len(),
            lipsync = self.lipsync_pending(),
            "offline render waits for plugin loads / plugin-state round-trip / lip-sync"
        );
        self.cur.transport.pending_render = Some(render);
    }

    /// 預かった要求を、待つものが無くなっていれば出す。**`handle_event` の一番外側の終わりから呼ぶ
    /// 唯一の口** — 読み込みが確定する経路 (応答 / 失敗 / 読み込み中の device を消す編集・undo・トラック削除) のどれで
    /// 空になっても、その操作の副作用が全部済んだ後で出す (経路ごとに発火を撒くと、撒き忘れた経路で要求が永久に残る)。
    ///
    /// 再生 (A7) は asset decode も揃ってから。預かった順 (再生 → 描画) に出す — 画面を塞ぐ描画を預かったときは
    /// [`Self::defer_render`] が再生の予約を捨てているので、ここで再生と描画が衝突するのは Bounce / Glue だけで、
    /// それは「再生中に Bounce を押した」のと同じ。
    pub(crate) fn resume_after_plugin_loads(&mut self) {
        if self.shutdown.is_shutting_down() || self.plugin_loads_pending() {
            return;
        }
        if self.cur.transport.pending_play.is_some() && !self.audio_decode_pending() {
            self.fire_pending_play();
        }
        // 描画は、ほかの待つもの ([`Self::render_wait`]) も済んでから。どれも済む / 中止される経路が `handle_event` を
        // 通るので、ここで待てば済んだ直後に出る。
        if self.pending_render_wait().is_some() {
            return;
        }
        let Some(render) = self.cur.transport.pending_render.take() else {
            return;
        };
        tracing::info!(render = render.name(), "nothing left to wait for; starting the offline render");
        match render {
            PendingRender::Wav { path, range } => self.export_wav_to(path, range),
            PendingRender::Video { output_path, range_beats, opts } => {
                self.action_begin_export_mp4(output_path, range_beats, opts);
            }
            PendingRender::Loudness { range } => self.begin_loudness_analysis(range),
            PendingRender::Bounce { target } => {
                let started = self.request_bounce(target);
                self.continue_bounce(started);
            }
            PendingRender::Glue { sel, label } => self.glue_selection(sel, label),
        }
    }

    /// `done` 以外のタブが預かっている描画も、待つもの (`done` の読み込みなど) が無くなっていれば出す。`done` が聞いた漢字の読みは
    /// ほかのタブには入っていないので、聞いてから、それも待つ。
    pub(crate) fn resume_renders_in_other_tabs(&mut self, done: ProjectKey) {
        let waits = |p: &ProjectState| p.key != done && p.transport.pending_render.is_some();
        let others = self.tabs.parked.iter().chain([&self.cur]).filter(|p| waits(p)).map(|p| p.key);
        for key in others.collect::<Vec<_>>() {
            self.with_project(key, |app| {
                let opened = app.cur.song_doc.begin_event(crate::state::song_doc::GENERIC_UNDO_LABEL);
                app.resume_lyric_readings();
                app.resume_after_plugin_loads();
                app.cur.song_doc.end_event(opened);
            });
        }
    }

    /// 開始を待っている描画のうち `which` に当たるものを取り消す (まだ何も始めていないので捨てるだけ)。取り消したら `true`。
    pub(crate) fn cancel_pending_render(&mut self, which: impl FnOnce(&PendingRender) -> bool) -> bool {
        let Some(render) = self.cur.transport.pending_render.take_if(|r| which(r)) else {
            return false;
        };
        if matches!(render, PendingRender::Bounce { .. }) {
            self.abort_bounce();
        }
        self.ui_ephemeral.status_message = format!("{}をキャンセルしました", render.name());
        true
    }

    /// オフライン描画 `what` を新しく始められないなら、理由を status に出して `true`。engine の offline render は
    /// 同時に 1 本なので、走っている描画か、読み込み待ちで開始を預かっている描画があれば始めない。全入口 (書き出し /
    /// 解析 / Bounce / Glue) がこれ 1 つを見て、ほかのタブの描画も数える — 入口ごとに「自分と同じ種類だけ」を見ていると、別の種類が走っている
    /// 最中に始めて engine に弾かれる (書き出し中の Bounce、Bounce 中の書き出し)。
    ///
    /// 音が出なくなった plugin ([`PluginProblem::is_lost`]) が鳴る所に残っている間も始めない: 描いても、その音が抜けたものが
    /// 出来上がる。最初から読み込めていない plugin のある曲は始める (インスペクタと開いたときの一覧に出ている)。
    ///
    /// 描く間は曲に書けないので、歌詞の欄に打ちかけの字もここで書いておく。
    pub(crate) fn refuse_render(&mut self, what: &str) -> bool {
        self.write_typed_lyric_to_render();
        // ほかのタブが聞いていた漢字の読みを、このタブではまだ聞いていないことがある (聞けば、入口がそれを待つ)。
        self.resume_lyric_readings();
        let busy = if let Some(render) = &self.cur.transport.pending_render {
            format!("{}の開始待ち ({})", render.name(), self.render_wait_reason())
        } else if self.cur.loudness.phase.is_busy() {
            "ラウドネス解析の実行中".to_string()
        } else if self.export_or_analysis_busy() {
            "書き出しの実行中".to_string()
        } else if self.cur.pipc.pending_clip_fx_bounce.is_some() || self.cur.pipc.pending_vocal_synth_bounce.is_some() {
            "Bounce の実行中".to_string()
        } else if self.cur.pipc.pending_glue_bake.is_some() {
            "Glue の実行中".to_string()
        } else if self.tabs.parked.iter().any(ProjectState::holds_offline_render) {
            "別のタブの書き出し・解析・Bounce・Glue の実行中".to_string()
        } else if let Some(lost) = self.lost_plugins_note() {
            self.ui_ephemeral.status_message =
                format!("{what}: 音の出ないプラグインがあるため開始できません — {lost} ({LOST_PLUGIN_RECOVERY})");
            return true;
        } else {
            return false;
        };
        self.ui_ephemeral.status_message = format!("{what}: {busy}のため開始できません");
        true
    }

    /// 鳴る所に残っている、音が出なくなった plugin の名前と理由 (信号順)。
    fn lost_plugins_note(&self) -> Option<String> {
        let failed = &self.cur.pipc.failed_plugin_loads;
        if !failed.values().any(PluginProblem::is_lost) {
            return None;
        }
        let song = self.cur.song_doc.song();
        let notes: Vec<String> = song
            .live_plugins()
            .filter_map(|p| {
                let problem = failed.get(&p.id).filter(|problem| problem.is_lost() && self.is_rendered(p.id))?;
                Some(format!("{}: {}", self.resolve_name(p), problem.why()))
            })
            .collect();
        (!notes.is_empty()).then(|| notes.join("、"))
    }

    /// 曲を描くとき、この plugin を鳴らすか (オフにしてある物と、無効なトラックの物は鳴らさない)。
    pub(crate) fn is_rendered(&self, device_id: u64) -> bool {
        let song = self.cur.song_doc.song();
        self.is_live_device(device_id)
            && song
                .device_owner_track(device_id)
                .and_then(|track| song.fx_chain_by_track_id(track))
                .is_some_and(|devices| played_plugin_ids(devices, RenderScope::Mix).contains(&device_id))
    }

    /// 再生を始められない理由。オフライン描画が engine を占有している間と、画面を塞ぐ描画 (書き出し / 解析) が読み込み
    /// 待ちで開始を待っている間は再生しない。
    #[must_use]
    pub(crate) fn offline_render_refuses_play(&self) -> Option<&'static str> {
        let waiting_export = self.cur.transport.pending_render.as_ref().is_some_and(PendingRender::is_export);
        if self.loudness_in_progress() {
            Some("ラウドネス解析中は再生できません")
        } else if self.export_or_analysis_busy() || waiting_export {
            Some("書き出し中は再生できません")
        } else if self.offline_render_busy() {
            // bounce / Glue の焼き込みも同じ freewheel を占有する。
            Some("焼き込み中は再生できません")
        } else {
            None
        }
    }

    /// ラウドネス解析が進行中か (読み込み待ちで開始を待っている間を含む)。レポート窓の暗転・入力遮断・中止ボタンは
    /// これを見る (待っている間も解析は始まっている扱い)。
    #[must_use]
    pub fn loudness_in_progress(&self) -> bool {
        self.cur.loudness.phase.is_busy()
            || matches!(self.cur.transport.pending_render, Some(PendingRender::Loudness { .. }))
    }
}
