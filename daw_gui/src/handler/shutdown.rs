//! handler::shutdown — r.md #61: 終了シーケンスの実行 (`AppData` 側)。
//!
//! 状態機械そのものは [`crate::shutdown`]。ここはその状態遷移に伴う
//! **副作用** (子プロセスへのコマンド送出 / VOICEVOX engine 停止 /
//! recovery ファイル削除 / 完了判定) を持つ。
//!
//! 全終了経路 (✕ / Alt+F4 / File > 終了 / Ctrl+Q / smoke test /
//! 終了シグナル) は [`AppData::request_quit`] に合流する。

use std::time::Instant;

use common::protocol::{AudioCommand, ChildKind, PluginCommand};

use crate::app_types::DirtyGuardAction;
use crate::shutdown::QuitRequest;
use crate::state::AppData;
use crate::state::ui_ephemeral::GuardAfterSave;

impl AppData {
    /// **全終了経路の唯一の入口**。未保存なら確認モーダルを挟み (一度も保存していないプロジェクトは
    /// 聞かずに次の起動へ持ち越す — `handler::hold_over`)、通れば [`Self::begin_shutdown`] へ進む。
    ///
    /// ガード (dirty 確認 / `pending_state_queue` 待ち) は New / Open と共通の
    /// `request_guarded_action` をそのまま使う。
    ///
    /// **終了は New / Open より上位の意図**なので、それらのガードが保留中でも
    /// 置き換えて通す。置き換えないと `request_guarded_action` の再入ガード
    /// (`dirty_guard.is_some()` 等) に黙って飲まれ、「OS のシャットダウンには
    /// 『未保存だから待って』と答えたのに、こちらは終了を始めていない」という
    /// 噛み合わない状態になる (New の確認モーダルを開いたまま席を立った場合)。
    pub fn request_quit(&mut self, req: QuitRequest) {
        tracing::info!(?req, tabs = self.tabs.len(), "request_quit");
        if self.shutdown.is_shutting_down() {
            return; // ✕ 連打 / メニューとショートカットの二重発火。
        }
        if req.skip_dirty_guard {
            // 人間の判断を仰げない自動実行 (smoke test)。確認モーダルを出す
            // 相手が居ないので、保留中のガード状態ごと捨てて直行する。
            self.clear_pending_guards();
            self.begin_shutdown(req);
            return;
        }
        // 既に「終了」を聞いている最中なら何もしない (モーダルを開き直さない)。
        if matches!(
            self.ui_ephemeral.dirty_guard,
            Some(DirtyGuardAction::Quit(_))
        ) {
            return;
        }
        // 「保存して続行」と答えた保存を待っている (30 秒までありうる)。もう聞かず、その保存の続きを終了にする。保存先の
        // 選択を待っているだけなら、最初から聞き直す。
        let waits_for_dialog = self.guard_waits_for_save_as();
        let saving = self.ui_ephemeral.guard_after_save.take_if(|_| !waits_for_dialog);
        if let Some(guard) = saving {
            if !matches!(guard.action, DirtyGuardAction::Quit(_)) {
                self.clear_pending_guards();
                self.reset_unreported_checks();
                self.for_each_tab(Self::write_lyric_before_closing);
            }
            self.ui_ephemeral.guard_after_save = Some(GuardAfterSave { action: DirtyGuardAction::Quit(req), ..guard });
            self.tell_quit_waits_for_render();
            return;
        }
        // 保留中のタブ閉じは終了で置き換える。round-trip 待ちの保存
        // (`pending_state_queue`) はそのまま残るので、drain 後に
        // `request_guarded_action` が終了で再評価する。
        self.clear_pending_guards();
        // r.md #160: 新しい終了の確認。plugin の中身の比較は全タブでやり直す。
        self.reset_unreported_checks();
        self.for_each_tab(Self::write_lyric_before_closing);
        // `docs/plan_project_tabs.md` Q9: 未保存タブを 1 つずつ確認してから終了する。
        self.continue_quit(req);
    }

    /// 保留中のガード意図を全部捨てる (置き換えの前段)。
    pub(crate) fn clear_pending_guards(&mut self) {
        self.ui_ephemeral.dirty_guard = None;
        self.ui_ephemeral.guard_after_save = None;
        // 保留は **タブごと** なので全部落とす (`docs/plan_project_tabs.md` §5.1)。
        self.for_each_tab(|app| app.cur.pipc.guard_pending_action = None);
        // 前回の終了の確認 (キャンセルされた) で決めた「次の起動へ持ち越す」も忘れる。自動実行の終了は
        // ここで倒したまま進むので、何も持ち越さない。
        self.reset_held_over();
    }

    /// 終了シーケンスを開始する。ここから先はユーザー入力を受け付けず、
    /// 「終了処理中…」だけを見せて、子プロセスの exit と動画の書き出しの後始末を待つ。
    ///
    /// 順序が意味を持つ:
    /// 1. 走行中のオフライン処理 (書き出し / ラウドネス解析) を中止する —
    ///    freewheel の最中に `Shutdown` を投げると、engine は render thread を
    ///    抱えたまま recv_loop を抜けることになる。
    /// 2. transport を止める — プラグインの `process()` を回している最中に
    ///    deactivate させない。
    /// 3. `PluginCommand::Shutdown` — 全 device を `teardown_device`
    ///    (stop_processing → deactivate → gui_destroy → drop) で畳ませ、
    ///    worker pool を止めて exit させる。
    /// 4. `AudioCommand::Shutdown` — CPAL stream を pause + drop させて exit。
    /// 5. VOICEVOX engine を止める (spawn したのが我々の場合だけ)。
    /// 6. 開いている picker / help を畳む — drain 中も event loop は回るので、
    ///    残しておくと「終了処理中…」の下に居座って見た目が壊れる。
    ///
    /// recovery ファイルの削除 (`on_shutdown`) は **ここではやらない**。
    /// 本当に終わるとき (`finish_shutdown`) に寄せる — drain の途中で
    /// OS に強制終了された場合、まだ終われていないのだから復旧候補は残るのが
    /// 正しい。
    ///
    /// 3 と 4 の順序: plugin_host は worker pool 越しに daw_audio と対で
    /// 動いているが、どちらの `Shutdown` ハンドラも相手の生死に依存しない
    /// (pool の停止は各プロセスが自分の側だけを畳む) ので、先に重い方
    /// (プラグインの unload) を投げて並行に進めさせる。
    pub fn begin_shutdown(&mut self, req: QuitRequest) {
        if !self.shutdown.begin(req.exit_code, Instant::now()) {
            return;
        }
        tracing::info!(exit_code = req.exit_code, "shutdown sequence started");
        crate::session_end::shutdown_began(req.exit_code);

        // (0) pipe loop に「これ以降の切断は crash ではない」と伝える。
        //     子が自力 exit すると pipe は子側から先に閉じるので、これが無いと
        //     reader が EOF を拾って `ChildDisconnected` を合成し、respawn が
        //     走って「終了しようとしているのに子が生き返る」。
        if let Some(sup) = self.ipc.supervisor.as_ref() {
            sup.begin_shutdown();
        }

        // (1) オフライン処理を中止。engine 側の render thread に「もう要らない」
        //     を伝えてから終了要求を出す。
        // `docs/plan_project_tabs.md` §5.4: 走っているかは **全タブ** を見る (engine の
        // オフライン描画は全体で 1 本なので、送るのは 1 回でよい)。背景タブの書き出しを
        // 止めずに daw_audio を落とすと、freewheel render を抱えたまま recv loop を抜ける。
        if self.any_tab_export_or_analysis_busy() {
            self.send_audio(AudioCommand::CancelExport);
        }
        // エディタの絵を撮るのをやめさせる (音の完了の知らせはもう受けないので、一時フォルダは `finish_shutdown` が消す)。
        self.for_each_tab(|app| {
            if let Some(capture) = app.cur.transport.pending_video_export.as_ref().and_then(|p| p.capture.as_ref()) {
                capture.stop();
            }
        });
        // in-process の映像 render はタブごとの cancel フラグで畳む。
        self.for_each_tab(AppData::cancel_inflight_video_export);
        // 読み込み待ちで預かった描画と、runner がまだ拾っていない画面の書き出しは、まだ何も始めていないので捨てるだけ
        // (待機表示も消える)。
        self.for_each_tab(|app| {
            app.cur.transport.pending_render = None;
            if app.cur.transport.screen_export_request.take().is_some() {
                app.cur.transport.export_stage = None;
            }
        });

        // (2) transport 停止。
        for key in self.tabs.order.clone() {
            self.send_audio(AudioCommand::Stop { project: key });
        }
        self.for_each_tab(|app| app.cur.transport.is_playing = false);
        // MIDI コントローラーを Standalone へ戻して閉じる (リファレンス p.14「ソフトが終わるときは
        // Standalone へ戻す」。戻さないと Launchpad の Session ボタンが DAW の無いまま点き続ける)。
        self.release_midi_devices();

        // (3)(4) 子プロセスへ終了要求。
        self.send_plugin(PluginCommand::Shutdown);
        self.send_audio(AudioCommand::Shutdown);

        if let Some(auditioner) = &mut self.ui_ephemeral.browser.auditioner {
            auditioner.close();
        }

        // (5) VOICEVOX engine (我々が spawn したものだけ)。
        self.stop_spawned_voicevox_engine();

        // (6) 開いている picker / help を畳む。以後 `handle_event` は全 event を
        //     捨てるので操作は届かないが、描かれたままだと「終了処理中…」の下に
        //     残って見た目が壊れる (暗幕も二重になる)。
        self.close_transient_ui();
    }

    /// 文字を打つ picker / dialog を畳む。未保存の確認を出すときにも呼ぶ — 開いたままだと入力欄が
    /// フォーカスを持ち続け、確認の Y / N がそこへ文字として入る。
    pub(crate) fn close_pickers(&mut self) {
        self.ui_ephemeral.is_plugin_picker_open = false;
        self.cur.peph.font_picker = None;
        self.ui_ephemeral.track_preset_dialog = None;
        self.cur.peph.send_picker = None;
        self.cur.peph.fm4_preset = crate::state::fm4_preset::Fm4PresetUi::default();
    }

    /// 終了に入るときに畳む一時 UI。ここに挙げ忘れても **数秒だけ古いパネルが
    /// 見えるだけ** (操作は `handle_event` の gate が全部落とす) なので、
    /// 「列挙漏れ = 永久ロック」の失敗モードにはならない。
    pub(crate) fn close_transient_ui(&mut self) {
        self.close_pickers();
        self.ui_ephemeral.export_range_picker = None;
        self.ui_ephemeral.show_recovery_modal = false;
        self.ui_prefs.is_help_open = false;
    }

    /// 子プロセスの exit と動画の書き出しの後始末を観測し、全部終わっていれば (or 期限を過ぎていれば)
    /// 終了シーケンスを完了させる。runner が frame ごと + deadline 到達で呼ぶ。
    ///
    /// 動画を待つのは、書きかけのファイルを消してから終わるためと、encoder (NVENC) を閉じている途中で普通の `exit()` に
    /// 入るとプロセスが残るため (期限を過ぎたら `_exit` で終える — [`crate::session_end`])。
    ///
    /// 子の完了判定に返信 event を使わないのは、「返事を書けた」と「プラグインを unload
    /// し終えた」が別の事実だから。欲しい保証は後者だけで、それを外から
    /// 確かめられるのはプロセスの exit しかない。
    pub fn poll_shutdown(&mut self) {
        if !self.shutdown.is_draining() {
            return;
        }
        // supervisor 無し (script / test 経路) は、待つ子が居ない。
        let live = self.ipc.supervisor.as_ref().map_or_else(Vec::new, |sup| sup.poll_live_children());
        let writing_video = self.any_tab_writing_video();
        let now = Instant::now();
        let auditioning = self.is_closing_auditioner();
        if live.is_empty() && !writing_video && !auditioning {
            tracing::info!(
                elapsed_ms = self.shutdown.elapsed(now).as_millis() as u64,
                "all child processes exited and no video is being written"
            );
            self.shutdown.finish();
            self.finish_shutdown();
            return;
        }
        if self.shutdown.deadline().is_some_and(|d| now >= d) {
            // 知らせる先はログだけ (画面はもう畳まれる)。
            let names: Vec<&str> = live.iter().map(|k| k.as_str()).collect();
            tracing::warn!(
                stragglers = ?names,
                writing_video,
                auditioning,
                timeout_ms = crate::shutdown::DRAIN_TIMEOUT.as_millis() as u64,
                "shutdown did not complete in time; killing the remaining children and exiting without waiting"
            );
            self.shutdown.give_up();
            self.finish_shutdown();
        }
    }

    /// 試聴のプラグインを、まだ畳んでいるか。
    pub(crate) fn is_closing_auditioner(&self) -> bool {
        self.ui_ephemeral.browser.auditioner.as_ref().is_some_and(|a| !a.has_closed())
    }

    fn any_tab_writing_video(&self) -> bool {
        self.cur.transport.is_writing_video() || self.tabs.parked.iter().any(|ps| ps.transport.is_writing_video())
    }

    /// `Finished` になったときの片付け。**recovery ファイルと未保存の置き場の削除はここ** (次の起動へ持ち越す
    /// タブのものは残す)。
    ///
    /// drain の開始時に消すと、teardown に数秒かかる間に autosave が書き直したり
    /// (event gate で塞いだが)、OS に強制終了されて「まだ終われていないのに
    /// 復旧候補だけ消えている」状態になりうる。「本当に終わる瞬間に消す」が正しい。
    fn finish_shutdown(&mut self) {
        // 書き出しの完了の知らせは、終了に入ると届かない。
        self.for_each_tab(AppData::remove_export_temp_wav);
        // 期限を過ぎたときは daw_audio がまだ書いていることがあり、消しても作り直されうる (残したものは、保存のときの掃除 `sweep_bundle` が拾う)。
        if !self.shutdown.forced() {
            self.for_each_tab(AppData::remove_unfinished_bakes);
        }
        self.for_each_tab(|app| {
            drop(app.cur.transport.pending_video_export.take().and_then(|p| p.capture).map(crate::editor_reel::EditorCapture::finish));
        });
        self.on_shutdown();
    }

    /// 「終了処理中…」モーダルに出す 1 行。
    ///
    /// 経過秒を出すのは **止まっていないことを見せる**ため。どの子が残って
    /// いるかはログ側 (`poll_shutdown` の warn) に出す — 画面に
    /// 「daw_plugin_host」と書いても曲を作っている人には何の助けにもならない。
    #[must_use]
    pub fn shutdown_status_line(&self, now: Instant) -> String {
        let doing = if self.any_tab_writing_video() {
            "動画の書き出しを中止しています…"
        } else {
            "プラグインを解放しています…"
        };
        match self.shutdown.elapsed(now).as_secs() {
            0 => doing.to_string(),
            secs => format!("{doing} ({secs} 秒)"),
        }
    }

    /// (r.md #61) **我々が spawn した** VOICEVOX engine を止める。
    ///
    /// ユーザーが自分で立ち上げていた engine は `spawned_engine` が `None` の
    /// ままなので触らない (`ensure_voicevox_engine` は `is_running()` が false
    /// のときしか spawn しない)。
    ///
    /// engine は状態を持たない HTTP サーバで、公式に graceful shutdown の
    /// エンドポイントを持たない。したがって `kill` が正しい終わり方
    /// (プラグインのような「畳む手順」が存在しない)。job は取りこぼし
    /// (kill 失敗) の backstop として残る。
    fn stop_spawned_voicevox_engine(&mut self) {
        let slot = std::sync::Arc::clone(&self.voicevox.spawned_engine);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        // **先に旗を立てる**。`is_running()` の HTTP タイムアウトを待っている
        // launcher スレッドが後から spawn に成功したとき、job が閉じた後で
        // 孤児にならないよう自分で殺してもらう。
        guard.shutting_down = true;
        let Some(mut child) = guard.child.take() else {
            return;
        };
        match child.kill() {
            Ok(()) => {
                // 回収する (ゾンビを残さない)。
                let _ = child.wait();
                tracing::info!("stopped the VOICEVOX engine we spawned");
            }
            Err(e) => tracing::warn!(error = ?e, "failed to stop the VOICEVOX engine"),
        }
    }

    /// respawn を抑止すべきか。終了シーケンス中の切断は「crash」ではなく
    /// **こちらが頼んだ結果**なので、子を生き返らせてはいけない。
    #[must_use]
    pub(crate) fn suppress_child_respawn(&self, kind: ChildKind) -> bool {
        if self.shutdown.is_shutting_down() {
            tracing::info!(?kind, "child disconnected during shutdown; not respawning");
            return true;
        }
        false
    }
}
