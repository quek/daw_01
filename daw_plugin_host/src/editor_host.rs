//! エディタ窓の開閉と、プラグイン発の非同期要求 ([`HostNotify`]) の処理 (`PluginHost` の一部)。

use anyhow::Result;
use common::protocol::{DeviceAddr, PluginEvent};

use crate::host_notify::HostNotify;
use crate::os_loop::pump_pending_messages;
use crate::{PluginHost, editor_keys, editor_window, plugin_instance};

impl PluginHost {
    /// open the plugin editor inside a top-level window THIS process owns.
    /// On success the `EditorWindow` is stored in the record. On failure the
    /// plugin GUI and the window are torn down before returning.
    ///
    /// # 順序 (r.md #65)
    ///
    /// VST3 SDK editorhost (`window.cpp::show` + `WindowController::onShow`) と
    /// CLAP `gui.h` L19-33 に合わせた **「窓は隠したまま作る → プラグインを attach →
    /// 最後に 1 回だけ見せて前面化」**。
    ///
    /// 旧実装は `EditorWindow::create` の中で即 `ShowWindow(SW_SHOW)` していたため、
    /// (a) 中身の無いフレームが一瞬見え、(b) その表示で得た activation を attach 中に
    /// プラグインが作る一時 top-level に奪われ、(c) 最後の `SetForegroundWindow` は
    /// **ワンショットの `AllowSetForegroundWindow` 許可を使い切った後**なので拒否され得た。
    /// = 「タイトルバーが一瞬アクティブ色になってすぐ戻る」。activation を **1 回に
    /// まとめる**のが構造的な解。
    pub(crate) fn open_gui(
        &mut self,
        device: DeviceAddr,
        title: &str,
        saved: Option<common::model::EditorWindowGeometry>,
        owner: editor_window::OwnerBinding,
        route: common::protocol::EditorRoute,
    ) -> Result<Option<common::model::EditorWindowGeometry>> {
        if crate::shell_link::mode() == crate::shell_link::EditorShellMode::None {
            // `--editor-shell none` (nested を使えなかったときの行き先、§11)。理由は起動時の log に出ている。
            tracing::warn!(?device, "editor shell is disabled; not opening the editor");
            return Ok(None);
        }
        let Some(rec) = self.instances.get_mut(&device) else {
            return Ok(None);
        };
        let plugin = &mut rec.plugin;
        if !plugin.gui_is_embed_supported() {
            tracing::warn!(plugin = %plugin.name(), "plugin does not support an embedded gui");
            return Ok(None);
        }
        // CLAP embedded GUI sequence per gui.h:
        //   create → set_scale → can_resize → get_size → set_parent → show
        // ここでは set_scale を窓の作成後に呼ぶ (scale は host HWND の DPI から取るので)。
        // scale != 1.0 なら get_size を取り直して窓に当てる (下の `dpi_scale` の分岐)。
        // 全体の順序は `docs/plan_plugin_editor_topwindow.md` §窓契約 1 の open シーケンス。
        // set_size は初回 open では呼ばない (VCV Rack 対策、`docs/plan_plugin_editor_topwindow.md` §9-1)。
        plugin.gui_create_embedded()?;

        // pre-attach の可否。attach 後に再 query して貼り替える (Arturia 系は
        // attach 前に答えられない)。
        // **生の戻り値ごとログする** (r.md #65): 「false だった」だけだと、
        // プラグインが不可と答えたのか view が無くて問い合わせられなかったのかを
        // 区別できない。`phase` で pre/post を必ず分けて出す (post の行が本当に
        // 再 query の結果なのか、pre の値の再掲なのかもログから判る)。
        let probe = plugin
            .gui_sizer()
            .map_or_else(plugin_instance::ResizableProbe::unavailable, |s| s.can_resize());
        // r.md #65: 枠を出すかは **方針** (`should_offer_resize_frame`) が決める。
        // 申告値は捨てずにログへ (`verdict` / `queried` / `raw`)。
        let resizable = plugin_instance::should_offer_resize_frame(&probe);
        tracing::info!(
            target: "editor_resize",
            plugin = %plugin.name(),
            phase = "pre-attach",
            verdict = probe.verdict,
            queried = probe.queried,
            raw = format!("{:#x}", probe.raw),
            resize_frame = resizable,
            "canResize / can_resize probed"
        );
        // Default to a sane size when the pre-attach query is missing or
        // 0×0 (some VST3 editors only know their size after `attached`).
        let size = plugin
            .gui_get_size()
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or((800, 600));
        tracing::info!(
            plugin = %plugin.name(),
            resizable,
            width = size.0,
            height = size.1,
            has_saved_geometry = saved.is_some(),
            "plugin gui initial size"
        );

        // Create the host-owned top-level container (**hidden**).
        // r.md #65: owner = daw_gui の本体窓。これで
        // "An owned window is always above its owner in the z-order" が効き、
        // エディタ窓が本体窓の後ろに回らなくなる (REAPER の FX 窓と同じ構成)。
        let mut editor = match editor_window::EditorWindow::create(
            size.0,
            size.1,
            title,
            resizable,
            saved.map(|g| (g.x, g.y)),
            owner,
        ) {
            Ok(w) => w,
            Err(e) => {
                plugin.gui_destroy();
                return Err(anyhow::anyhow!("create editor window: {e}"));
            }
        };
        // 窓を出す (map する) 前に。
        crate::shell_link::set_route(device, editor.hwnd_u64(), route);
        // C1 (r.md #8): host HWND の DPI を query して set_scale に渡す。
        let dpi_scale = editor_window::window_dpi_scale(editor.hwnd_u64());
        if let Err(e) = plugin.gui_set_scale(dpi_scale) {
            tracing::warn!(error = ?e, scale = dpi_scale, "gui.set_scale failed (ignored)");
        }
        if (dpi_scale - 1.0).abs() > f64::EPSILON
            && let Some((sw, sh)) = plugin.gui_get_size().filter(|&(w, h)| w > 0 && h > 0)
        {
            editor.set_client_size(sw, sh);
        }

        // sizer は **attach の直前**に差し込む。
        // - 早すぎると (scale 反映のリサイズ等で) `attached` より前に `onSize` を
        //   呼んでしまう。editorhost はそんな呼び方をしない。
        // - 遅すぎると `attached` の内側から来る `resizeView` を捌けない
        //   (`iplugview.h`: *"in this call the plug-in could call a
        //   IPlugFrame::resizeView ()!"*)。
        if let Some(sizer) = plugin.gui_sizer() {
            editor.attach_sizer(sizer);
        }

        if let Err(e) = plugin.gui_set_parent_hwnd(editor.hwnd_u64()) {
            // `editor` drops here → DestroyWindow.
            plugin.gui_destroy();
            drop(editor);
            return Err(e);
        }

        // Some plugins post themselves an internal "finish init" message
        // from inside set_parent — pump once before show.
        pump_pending_messages();

        // r.md #65: attach 直後の view (HWND + style) を基準値として控える。
        // 以後 `WM_ACTIVATE` のたびに突き合わせ、「view がコンテナから外れて
        // top-level popup に化けた」瞬間を **ログだけで** 特定できるようにする。
        editor.record_view_baseline();

        match plugin.gui_show() {
            Ok(true) => {}
            Ok(false) => {
                // VCV Rack 2 returns false even though its GUI is visible.
                tracing::warn!(
                    plugin = %plugin.name(),
                    "gui.show returned false; keeping GUI alive (plugin may have already shown itself)"
                );
            }
            Err(e) => {
                plugin.gui_destroy();
                drop(editor);
                return Err(e);
            }
        }

        // attach 後の可否でスタイルを貼り替える (pre-attach 値の焼き込みは
        // 「attach 後にしか答えないプラグインが恒久的に固定枠になる」退行を作る)。
        let probe_now = plugin
            .gui_sizer()
            .map_or_else(plugin_instance::ResizableProbe::unavailable, |s| s.can_resize());
        let resizable_now = plugin_instance::should_offer_resize_frame(&probe_now);
        tracing::info!(
            target: "editor_resize",
            plugin = %plugin.name(),
            phase = "post-attach",
            verdict = probe_now.verdict,
            queried = probe_now.queried,
            raw = format!("{:#x}", probe_now.raw),
            resize_frame = resizable_now,
            changed_from_pre_attach = resizable_now != resizable,
            "canResize / can_resize probed"
        );
        if resizable_now != resizable {
            editor.set_resizable(resizable_now);
        }

        // re-query the size AFTER attach/show (Arturia 系は attach 前 0×0)。
        let plugin_size = plugin
            .gui_get_size()
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or(size);
        // 前回セッションのサイズは **resizable のときだけ**復元する
        // (CLAP `gui.h` の手順 9 と同じ規約)。矯正を通してからホスト起点として
        // 適用する = `WM_SIZE` がプラグインへ `onSize` / `set_size` を届ける。
        let target_size = match saved.filter(|_| resizable_now) {
            Some(g) if g.width > 0 && g.height > 0 => plugin
                .gui_sizer()
                .map_or((g.width, g.height), |s| {
                    s.constrain_client_size(g.width, g.height)
                }),
            _ => plugin_size,
        };
        editor.set_client_size(target_size.0, target_size.1);

        // 表示 + 前面化はここ 1 回だけ。
        editor.show_and_focus();
        let geometry = editor.geometry();
        // open 中の `set_client_size` / `set_resizable` が `WM_SIZE` / `WM_MOVE` を
        // 起こして dirty を立てているので、ここで**食べておく**。残すと直後の
        // `poll_editor_geometry` が同じ値をもう 1 通送る。
        let _ = editor.take_geometry_change();
        // r.md #36: キー横取りフックの hwnd → device 索引に載せる (窓を壊す側で外す)。
        editor_keys::with_router(|r| r.register_editor(device, editor.hwnd_u64()));
        rec.editor = Some(editor);
        // r.md #36: プラグインが GUI 生成時に自前のフックを張っていても、 我々が連鎖の
        // 先頭に居るように張り直す。
        editor_keys::reinstall_hook();

        tracing::info!(
            plugin = %rec.plugin.name(),
            width = geometry.width,
            height = geometry.height,
            x = geometry.x,
            y = geometry.y,
            resizable = resizable_now,
            "plugin gui opened"
        );
        Ok(Some(geometry))
    }

    /// `PluginCommand::ResizeSlotGui`。
    pub(crate) fn resize_slot_gui(&mut self, device: DeviceAddr, width: u32, height: u32) {
        let Some(rec) = self.instances.get(&device) else { return };
        let Some(editor) = rec.editor.as_ref() else { return };
        let asked = (width.max(1), height.max(1));
        let size = rec.plugin.gui_sizer().and_then(|sizer| {
            let probe = sizer.can_resize();
            if !plugin_instance::should_offer_resize_frame(&probe) {
                return None;
            }
            let size = sizer.constrain_client_size(asked.0, asked.1);
            // 変えられないと答え、実際に今の大きさへ直してくるプラグイン (VST3)。
            let kept = || {
                let now = editor.geometry();
                size != asked && size == (now.width, now.height)
            };
            (probe.verdict || !kept()).then_some(size)
        });
        match size {
            Some((w, h)) => editor.set_client_size(w, h),
            None => self.emit(PluginEvent::SlotGuiResizeRefused { device }),
        }
    }

    /// close the editor for `device`: tear the plugin GUI down
    /// (`gui_hide` → `gui_destroy`) BEFORE destroying the container window,
    /// then notify daw_gui. Idempotent.
    pub(crate) fn close_slot_gui(&mut self, device: DeviceAddr) {
        // r.md #65: 窓を壊す前に最後のジオメトリを送る (次回 open で復元する)。
        // rect が変わるたびにも送っているが、閉じる直前の 1 発が「最後に見た形」を確定させる。
        // **最小化したまま閉じた場合は送らない** (`persistable_geometry` が None) —
        // `(-32000,-32000)` / `0×0` を保存すると次回 1×1 の窓で開いてしまう。
        let last_geometry = self
            .instances
            .get(&device)
            .and_then(|rec| rec.editor.as_ref())
            .and_then(editor_window::EditorWindow::persistable_geometry);
        if let Some(geometry) = last_geometry {
            self.emit(PluginEvent::SlotGuiGeometry { device, geometry });
        }
        // r.md #65: 破棄すると **アクティブは owner ではなく Alt+Esc 順の次の窓**へ
        // 移る (window-features "Destroying a Window")。前面が自分のグループだった
        // ときだけ、破棄後に owner (daw_gui 本体窓) へ明示的に戻す。判定は破棄の
        // **前**に取る (破棄後では自分の窓がもう無く、判定材料が消えている)。
        let restore_foreground = self
            .instances
            .get(&device)
            .and_then(|rec| rec.editor.as_ref())
            .and_then(editor_window::EditorWindow::owner_to_restore_if_foreground);
        // r.md #138: 窓が閉じると取り直しの poll が止まるので、最後の 1 回をここで取る。
        if self.instances.get(&device).is_some_and(|rec| rec.editor.is_some()) {
            self.refresh_key_names(device);
        }
        if let Some(rec) = self.instances.get_mut(&device) {
            let _ = rec.plugin.gui_hide();
            rec.plugin.gui_destroy();
            // Drop = DestroyWindow, run after gui_destroy detached the child.
            rec.editor = None;
        }
        if let Some(owner) = restore_foreground {
            editor_window::restore_foreground_to_owner(owner);
        }
        // r.md #36: 窓を壊すと対応する key-up はもう届かないので索引から外す
        // (横取り中の記録も一緒に捨てる)。
        editor_keys::with_router(|r| r.unregister_editor(device));
        // r.md #49: 窓が 1 枚も無いプロセスは定義上アクティブでない。アクティブな窓を
        // 閉じた場合 activation は他プロセスへ移るが、破棄済みの窓に `WM_ACTIVATEAPP`
        // は届かないので、ここで明示的に落とす (これが無いと daw_gui が
        // 「プラグイン GUI がアクティブなまま」と誤認して永久に park しない)。
        if self.instances.values().all(|r| r.editor.is_none()) {
            editor_window::clear_windows_active();
        }
        self.emit(PluginEvent::SlotGuiClosed { device });
    }

    pub(crate) fn handle_notify(&mut self, n: HostNotify) {
        match n {
            // r.md #65: プラグイン起点 resize の **非同期フォールバック**。
            // 通常は `Vst3PlugFrame::resizeView` / CLAP `request_resize` が
            // `editor_window::plugin_requested_resize` で同期処理を完了させるので
            // ここには来ない。来るのは (a) GUI をまだ開いていない、(b) plugin-main
            // 以外のスレッドから CLAP `request_resize` (= `[thread-safe]`) が来た、の 2 つ。
            // **同じ関数へ合流させる**ので、経路が 2 本でも実装は 1 本 (SSoT)。
            HostNotify::Resize(device, w, h) => {
                let Some(rec) = self.instances.get(&device) else {
                    return;
                };
                let Some(win) = rec.editor.as_ref() else {
                    // GUI 未 open。窓が無いので何もできない (次の open が
                    // プラグインの `get_size` を読んで正しいサイズで作る)。
                    return;
                };
                let outcome = editor_window::plugin_requested_resize(win.hwnd_u64(), w, h);
                if outcome != editor_window::PluginResizeOutcome::Applied {
                    tracing::debug!(?device, w, h, ?outcome, "deferred plugin resize not applied");
                }
            }
            HostNotify::Closed(device) => {
                self.close_slot_gui(device);
            }
            // CLAP `clap_host_gui.request_show` / `request_hide`。
            // r.md #65: show は `hide()` で隠した窓を **見せ直せる**ようにする
            // (`SetForegroundWindow` だけでは非表示の窓は出てこない)。
            HostNotify::Show(device, show) => {
                if let Some(rec) = self.instances.get(&device)
                    && let Some(win) = rec.editor.as_ref()
                {
                    if show {
                        win.show_and_focus();
                    } else {
                        win.hide();
                    }
                }
            }
            HostNotify::Restart(device, kind) => {
                self.handle_restart(device, kind);
            }
            HostNotify::MainThreadCallback(device) => {
                // CLAP `request_callback` → `on_main_thread()` (この thread =
                // CLAP main-thread)。
                if let Some(rec) = self.instances.get_mut(&device) {
                    rec.plugin.on_main_thread();
                }
            }
            HostNotify::LatencyChanged(device) => {
                self.requery_latency_and_emit(device);
            }
            HostNotify::ParamsRescan(device) => {
                self.emit_param_list(device);
            }
            HostNotify::KeyNamesChanged(device) => {
                self.emit_key_names(device);
            }
        }
    }

    /// r.md #65: エディタ窓の位置 / サイズが変わった分を daw_gui へ流す。
    /// dirty を立てるのは `WM_MOVE` / `WM_SIZE` だけ (`EditorWindow::take_geometry_change`)。
    /// ドラッグ中は modal ループでこの poll が回らないので、確定後に 1 回だけ送る。
    pub(crate) fn poll_editor_geometry(&mut self) {
        let changes: Vec<(DeviceAddr, common::model::EditorWindowGeometry)> = self
            .instances
            .iter()
            .filter_map(|(&id, rec)| {
                rec.editor
                    .as_ref()
                    .and_then(|w| w.take_geometry_change())
                    .map(|g| (id, g))
            })
            .collect();
        for (device, geometry) in changes {
            self.emit(PluginEvent::SlotGuiGeometry { device, geometry });
        }
    }

    /// r.md #65: modal move/size ループ (キャプション / サイズ枠のドラッグ) の
    /// **最中に**回してよい周期処理だけを実行する。
    ///
    /// **command / notify の drain はここでやらない**。`CloseSlotGui` や
    /// `HostNotify::Closed` は `DestroyWindow` に至り、いま WNDPROC が実行中の
    /// その窓を壊してしまう (modal ループの内側からの自窓破棄)。ドラッグが終われば
    /// `DefWindowProc` が返って外側の loop 先頭へ戻り、そこで即座に drain される
    /// ので、遅れるだけで落ちるものは無い。
    #[cfg(windows)]
    pub(crate) fn pump_modal(&mut self) {
        // (r.md #5 ARA2) Melodyne の解析はここが止まると進まない。
        self.notify_ara_model_updates();
        // r.md #49: ドラッグ中に activation が変わることがある (別プロセスへ移る等)。
        if let Some(active) = editor_window::take_activation_change() {
            self.emit(PluginEvent::HostWindowsActive(active));
        }
    }

    /// editor 窓が閉じられた分の close 処理。入口は 2 つある:
    ///
    /// 1. user が ✕ を押した (WNDPROC が flag を立て、この loop が poll する)。
    /// 2. **窓が我々の与り知らぬところで消えた** (r.md #65)。owner を daw_gui の
    ///    本体窓にしたので、daw_gui が異常終了すると Windows が
    ///    *"The system automatically destroys an owned window when its owner is destroyed."*
    ///    に従ってコンテナごと破棄する。このとき ✕ は押されないので 1. では拾えない。
    ///
    /// どちらも `close_slot_gui` の同じ close flow
    /// (`gui_destroy` → editor drop → `SlotGuiClosed`) に合流させる。
    /// **plugin に `removed()` を通す経路を飛ばさない**のが要点で、飛ばすと
    /// `IPlugView` が attach 済みのまま残る。
    pub(crate) fn poll_editor_close_requests(&mut self) {
        let to_close: Vec<DeviceAddr> = self
            .instances
            .iter()
            .filter(|(_, rec)| {
                rec.editor.as_ref().is_some_and(|w| {
                    // `take_close_request` は副作用 (flag を落とす) があるので先に評価する。
                    let requested = w.take_close_request();
                    if requested {
                        // r.md #65: `WM_CLOSE` のログと対にして「✕ が押された」→
                        // 「poll が拾った」→「破棄した」の 3 点が全部見えるようにする
                        // (どこで切れているかを 1 往復で特定するため)。
                        tracing::info!(
                            target: "editor_resize",
                            hwnd = format!("{:#x}", w.hwnd_u64()),
                            "close request picked up by the plugin-main poll"
                        );
                        return true;
                    }
                    if !w.is_window_alive() {
                        tracing::warn!(
                            target: "editor_resize",
                            hwnd = format!("{:#x}", w.hwnd_u64()),
                            "editor container vanished without a close request \
                             (owner destroyed?) — running the normal close flow"
                        );
                        return true;
                    }
                    false
                })
            })
            .map(|(&id, _)| id)
            .collect();
        for device in to_close {
            self.close_slot_gui(device);
        }
    }
}
