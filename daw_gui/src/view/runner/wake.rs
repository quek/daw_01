//! 別スレッドからの `AppEvent` の受け口。winit 0.31 は user event を廃止したので、event は
//! `AppEventSender` (mpsc + `wake_up`) で届き、ここで drain して `AppData` へ流す。
//! `Runner` の private field を触るので子モジュール。

use super::*;
use crate::view::shortcuts::ForwardedKey;

/// winit へ渡す handler。`run_app` は handler の所有を取るので、`run` が結末を読めるよう
/// `Runner` は共有で持つ。winit の callback は再入しない (Windows の drag ループ中の
/// event は winit が buffer する)。
pub(super) struct RunnerHandle(pub(super) Rc<RefCell<Runner>>);

impl ApplicationHandler for RunnerHandle {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.0.borrow_mut().can_create_surfaces(event_loop);
    }
    fn new_events(&mut self, event_loop: &dyn ActiveEventLoop, cause: winit::event::StartCause) {
        self.0.borrow_mut().new_events(event_loop, cause);
    }
    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        self.0.borrow_mut().window_event(event_loop, window_id, event);
    }
    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.0.borrow_mut().drain_app_events(event_loop);
    }
    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        // Windows の wake は高負荷で落ちうる (winit #3687)。取りこぼしはここで拾う。
        let mut runner = self.0.borrow_mut();
        runner.drain_app_events(event_loop);
        runner.drive_screen_export(event_loop);
        if let Some(state) = runner.state.as_mut() {
            editor_panels::guest_input(state);
        }
    }
}


impl Runner {
    /// 別スレッドから届いた `AppEvent` を全部処理する (`proxy_wake_up` / `about_to_wait`)。
    pub(super) fn drain_app_events(&mut self, event_loop: &dyn ActiveEventLoop) {
        // 処理中に積まれた分も同じ回で拾う (handle_app_event は他スレッドへ送ることがある)。
        while let Some(event) = self.events.try_recv() {
            self.handle_app_event(event_loop, event);
        }
    }

    pub(super) fn handle_app_event(&mut self, event_loop: &dyn ActiveEventLoop, event: AppEvent) {
        let Some(state) = self.state.as_mut() else { return };
        // `--script --gui`: 写しを見せてから、手の合図なら手を実行して終わる (app へは渡さない)。
        if let Some(script) = state.script.as_mut() {
            script.observe(&event);
            if matches!(event, AppEvent::ScriptStep) {
                if script.run_steps(&mut state.app) {
                    // `daw.*` 1 呼び出し = 1 frame の契約 (headless の `flush_after_call` と同じ)。
                    state.app.flush_all_song_sync();
                    state.window.request_redraw();
                }
                return;
            }
        }
        // 別インスタンスが起動を試み、 既存 (= この) ウィンドウへ
        // 前面化を要求してきた。 window 操作なので AppData ではなく runner が
        // 直接処理する: 最小化なら復元してフォアグラウンドへ。
        if let AppEvent::RaiseMainWindow { token } = event {
            let win = state.window.inner();
            win.set_minimized(false);
            win.focus_window();
            raise_on_wayland(win.as_ref(), token.as_deref());
            state.window.request_redraw();
            return;
        }
        // 曲もツールも変えないので、画面を描いている間だけ 1 フレーム頼む (省電力の間は、絵を最新に差し替えるだけ)。
        if matches!(event, AppEvent::EditorFrame) {
            editor_panels::serve_requests(state, event_loop);
            if Self::refresh_activity(state, Instant::now()) {
                state.window.request_redraw();
            }
            return;
        }
        // r.md #36: プラグインエディタ窓で押され、 **プラグインが消化しなかった** キー。
        // chord → shortcut 名の解決は `SHORTCUTS` (唯一の宣言) から引き、 解決済みの名前を
        // shortcut レイヤへ注入する。 これで着地点は `root.rs` の `take_shortcut` =
        // メインウィンドウで押した場合と完全に同一経路になり、 AppEvent の変換表も
        // 第 2 の dispatch も増えない。
        if let AppEvent::Plugin(common::protocol::PluginEvent::EditorKey { device, chord }) = event {
            let key = crate::view::shortcuts::forwarded_editor_chords()
                .into_iter()
                .find(|(c, _)| *c == chord)
                .map(|(_, key)| key);
            match key {
                Some(ForwardedKey::Shortcut(name)) => {
                    state.ui.inject_shortcut(name);
                    state.window.request_redraw();
                }
                // 窓は plugin_host の持ち物。閉じた後の帳簿は ✕ と同じく `SlotGuiClosed` で合わせる。
                Some(ForwardedKey::CloseEditor) => {
                    state.app.send_plugin(common::protocol::PluginCommand::CloseSlotGui { device });
                }
                None => {}
            }
            return;
        }
        // r.md #49: tick 系だけは「画面に出る値が変わったか」で再描画を決める。
        // 毎秒 30 回届くのに中身が同じ (停止中は playhead も peak も動かない) ため、
        // 従来はこれだけで 30fps 描き続けていた。他の event は**従来どおり無条件に
        // 再描画**する — 判定対象を「30Hz poll thread が出す tick」に閉じ込めることで、
        // 残り数百の variant に「立て忘れ = 画面が固まる」という新しい失敗モードを
        // 持ち込まない。
        //
        // `LauncherRowsTick` (r.md #87) と `Sampler(Tick)` (Global Sampler) も同じ
        // poll thread が毎 tick 送る。ここに入れ忘れると、停止中でも窓がアクティブな
        // 限り無条件再描画が 30fps で走り続け、#49 の省電力が事実上無効になる。
        // `DeviceSpectrumTick` (r.md #129) も同じ poll thread の tick (中身はダイジェストで指紋に入る)。
        let is_tick = matches!(
            event,
            AppEvent::Tick { .. }
                | AppEvent::ModScalarsTick { .. }
                | AppEvent::TrackVoicesTick { .. }
                | AppEvent::TrackPeaksTick { .. }
                | AppEvent::MasterMeterTick(_)
                | AppEvent::DeviceSpectrumTick { .. }
                | AppEvent::MetricsTick { .. }
                | AppEvent::SystemMetricsTick { .. }
                | AppEvent::LauncherRowsTick { .. }
                | AppEvent::Sampler(crate::event_sampler::SamplerEvent::Tick(_))
        );
        let before = is_tick.then(|| state.app.tick_visual_fingerprint());
        state.app.handle_event(event);
        // Launchpad の LED は窓を描かない間 (省電力 / 最小化) も追わせる (変わった LED だけ送る)。
        state.app.sync_surfaces();
        let changed = match before {
            Some(before) => state.app.tick_visual_fingerprint() != before,
            None => true,
        };
        // 省電力 (非アクティブ・停止中) が止めるのは **tick による描き続け** だけ。tick 以外の event (取り込み /
        // 波形の計算 / 書き出しの完了など) は 1 回きりの内容の変化なので、結果を描く 1 フレームは要る。止めると、
        // 外のアプリからファイルを落とした直後 (フォーカスは落とした元のアプリ) に、取り込んだ結果がマウスを
        // 動かすまで描かれなかった。
        let keep = Self::refresh_activity(state, Instant::now());
        if changed && (keep || !is_tick) {
            state.window.request_redraw();
        } else if !keep {
            // r.md #49: 子プロセスへの Song 同期は通常 `render_frame` の末尾で
            // 1 frame 1 回に coalesce される (docs/plan_arch_refactor.md §7.5)。
            // 省電力中はその口が来ないので、ここで流す。
            //
            // これが無いと、**裏で MIDI コントローラを触った編集が engine に
            // 届かない** (`AppEvent::MidiControlChange` → binding → param 変更は
            // フォーカスと無関係に届く)。`flush_song_sync` は epoch 差分ゲートなので、
            // 編集が無ければ no-op。
            //
            // **描画する側では呼ばない**。編集は必ず非 tick event か epoch を
            // 動かす tick から来るので `changed` が立ち、再描画 = frame flush が
            // 必ず後に続く。両方で呼ぶと、ドラッグ中に frame flush と tick flush が
            // 交互に走って `LoadSong` の送信回数が増える (coalesce の意味が薄れる)。
            state.app.flush_all_song_sync();
        }
        // 背景スレッド (IPC bridge) 経由の event で、 plugin state 取得待ちの
        // 非同期保存が完了して終了シーケンスが始まることがある (= 「保存して
        // 終了」 で plugin 有り project)。 ここで終了を拾う。
        self.drive_shutdown(event_loop);
    }
}

/// Wayland は `focus_window` が何もしないので、2 つ目の起動が運んだ token で `xdg_activation_v1` を使う。
/// token が無い (launcher の外から起動した) ときは何もできない (§7.4: `request_user_attention` へ落とす)。
fn raise_on_wayland(win: &dyn winit::window::Window, token: Option<&str>) {
    #[cfg(target_os = "linux")]
    if crate::display_backend::DisplayBackend::selected().is_wayland() {
        use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle};
        let Some(token) = token else {
            win.request_user_attention(Some(winit::window::UserAttentionType::Informational));
            return;
        };
        let (Ok(d), Ok(w)) = (win.display_handle(), win.window_handle()) else { return };
        if let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) = (d.as_raw(), w.as_raw()) {
            // SAFETY: `win` はこの呼び出しの間生きている本体窓。
            if let Err(e) = unsafe { crate::view::wayland_activation::activate(d.display.as_ptr(), w.surface.as_ptr(), token) } {
                tracing::warn!(error = %e, "xdg-activation failed");
            }
        }
    }
    let _ = (win, token);
}
