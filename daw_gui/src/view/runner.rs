//! winit::ApplicationHandler の実装。`AppEvent` を user event として走らせる。
//!
//! 役割:
//! - WindowAttributes でメインウィンドウを作る (resumed フェーズ)
//! - WindowEvent を gui_01 の AppEvent (`daw_ui_platform::AppEvent`) に変換し、
//!   `App::on_event` 相当の処理 (= InputAccumulator への ingest と redraw 要求) を行う
//! - background スレッドからの `AppEvent` (= `crate::app::AppEvent`) を user_event で受け、
//!   AppData::handle_event に流して redraw 要求
//!
//! gui_01 の `winit_backend::run_app` を直接使わない理由: あちらは
//! `EventLoop::<()>::new()` で user event を持たないため、background スレッド
//! からのイベント注入ができない。daw_gui は IPC bridge / autosave / midi / playhead
//! poll 等で多数の background スレッドからイベントを送るため独自に runner を持つ。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use daw_ui_core::{ArboardClipboard, InputAccumulator, UiHost};
use daw_ui_platform::{
    AppEvent as PlatformEvent, PhysicalPosition, PhysicalSize, WindowBackend,
};
use daw_ui_renderer::{Renderer, Scene};
use winit::application::ApplicationHandler;
use winit::event::{Ime as WinitIme, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{WindowAttributes, WindowId};

use crate::app::{AppData, AppEvent};
use crate::app_event_sender::{AppEventReceiver, AppEventSender};
use crate::video_compositor::CachedRingSlot;

mod os_file_drag;
mod preview_events;
mod wake;
use crate::view::shortcuts::daw_shortcut_map;
use daw_ui_platform::WinitWindow;
use daw_ui_platform::winit_backend::{
    FileDragTracker, map_button, map_button_source, map_key_event, map_modifiers, map_scroll,
    map_state, query_cursor_pos_in_window,
};

/// アプリ初期化で渡すパラメータ。`run` の中で main window を作って AppData を組み立てる。
pub struct RunnerInit {
    pub window_attrs: WindowAttributes,
    /// AppData をビルドする closure。引数:
    ///   - `AppEventSender` を受けて AppData の内部に保持してもらう
    pub build_app: Box<dyn FnOnce(AppEventSender) -> AppData + Send>,
    /// `--script <js> --gui`: JS ドライバの受け口 ([`RunnerScript`])。`None` = 人が操作する通常起動。
    pub script: Option<Box<dyn RunnerScript>>,
}

/// GUI モードで走る JS ドライバが runner に差し込む口 (実体は `crate::script::ScriptAttach`)。
///
/// script は別スレッドで boa を回し、`AppData` に触る手だけをここ経由で **event loop
/// スレッドに** 実行させる (= 人の操作と同じスレッド・同じ順)。runner は
/// (1) 届いた `AppEvent` を [`observe`](Self::observe) に見せ (子プロセスからの event の写しを
/// script が読めるように)、(2) `AppEvent::ScriptStep` が来たら [`run_steps`](Self::run_steps) で
/// 溜まった手を全部実行する。trait にしてあるのは runner を `script` feature から独立させるため。
pub trait RunnerScript: Send {
    /// runner が dispatch する直前の event を見せる (写しを取るだけ。消費はしない)。
    fn observe(&mut self, event: &AppEvent);
    /// 溜まった手を全部 `app` に対して実行する。1 手でも実行したら `true`。
    fn run_steps(&mut self, app: &mut AppData) -> bool;
}

/// r.md #61: 終了シーケンス中の再評価間隔。子プロセスの exit はイベントを
/// 伴わない (終了中は `ChildDisconnected` を合成しない) ので、`WaitUntil` で
/// 定期的に起きて `try_wait` する。「終了処理中… (N 秒)」の経過表示もこの周期。
const SHUTDOWN_TICK: std::time::Duration = std::time::Duration::from_millis(50);

/// event loop を回し、終了時のプロセス終了コードを返す。
///
/// r.md #61: 終了コードは `AppEvent::Quit` に載って来る (`--smoke-test` が
/// 判定結果を返すため)。通常の終了は常に 0。
pub fn run(init: RunnerInit) -> Result<RunnerOutcome, winit::error::EventLoopError> {
    let mut builder = winit::event_loop::EventLoop::builder();
    // r.md #106: モニタ構成の変更 (`WM_DISPLAYCHANGE`) を拾う。winit はこのメッセージを
    // イベントに翻訳しないので、message loop の hook で旗だけ立て、`new_events` で
    // 窓が画面外に取り残されていないかを見る。hook は消費せず (`false`) 素通し。
    let display_changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(windows)]
    {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        let flag = Arc::clone(&display_changed);
        builder.with_msg_hook(move |msg| {
            if msg.is_null() {
                return false;
            }
            // SAFETY: winit は GetMessage で埋めた `MSG` の pointer を渡す (callback の
            // 間だけ有効)。null は上で弾いた。読むだけ。
            let msg = unsafe { &*msg.cast::<windows::Win32::UI::WindowsAndMessaging::MSG>() };
            if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_DISPLAYCHANGE {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
            false
        });
    }
    let event_loop = builder.build()?;
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);

    // user event は廃止されたので、event は channel で運び proxy は起こすだけに使う。
    let (proxy, events) = crate::app_event_sender::channel(event_loop.create_proxy());
    let runner = Runner {
        attrs: Some(init.window_attrs),
        build_app: Some(init.build_app),
        script: init.script,
        proxy,
        events,
        file_drag: FileDragTracker::default(),
        exit_saved: false,
        display_changed,
        state: None,
        last_tick: Instant::now(),
        diag_window_start: None,
        diag_window_count: 0,
        diag_window_max_dt: std::time::Duration::ZERO,
        fps_window_start: Instant::now(),
        fps_window_frames: 0,
        own_dragged_files: Vec::new(),
    };
    // 0.31 の `run_app` は handler を `Box` で受けて返さない。結末の取り出しと、`run_app` が
    // `Err` で戻った (compositor の crash / ログアウト) ときの窓の状態の保存のために、
    // runner は共有して持ち、winit には薄い handle を渡す。
    let runner = Rc::new(RefCell::new(runner));
    let result = event_loop.run_app(Box::new(wake::RunnerHandle(Rc::clone(&runner))));
    let mut runner = runner.borrow_mut();
    // 通常の終了は `drive_shutdown` が済ませている (idempotent)。ここで保存するのは Err の経路。
    runner.save_state_on_exit();
    result?;
    Ok(runner.state.as_ref().map_or(
        RunnerOutcome {
            exit_code: 0,
            drained: false,
        },
        |s| RunnerOutcome {
            exit_code: s.app.shutdown.exit_code(),
            drained: s.app.shutdown.is_finished(),
        },
    ))
}

/// event loop の結末。
pub struct RunnerOutcome {
    /// プロセスの終了コード (`--smoke-test` の判定結果)。通常終了は 0。
    pub exit_code: u8,
    /// 終了シーケンスが完走した (= 子の exit を `DRAIN_TIMEOUT` ぶん待ち切った)。
    /// `false` なら event loop がエラーで落ちた等でシーケンスを通っていない。
    /// `Bootstrap::shutdown` はこれを見て待ちを二重にしないか決める。
    pub drained: bool,
}

struct RunnerState {
    /// `--script --gui` の JS ドライバ ([`RunnerScript`])。
    script: Option<Box<dyn RunnerScript>>,
    /// Wayland: 本体窓の xdg-foreign の export (窓と同じ寿命。drop で handle が無効になる)。
    _main_export: Option<crate::view::main_export::MainExport>,
    window: Arc<WinitWindow>,
    renderer: Renderer<WinitWindow>,
    ui: UiHost<AppData>,
    app: AppData,
    scene: Scene,
    input: InputAccumulator,
    /// 直前フレームで IME を有効化していたか (差分管理)。
    ime_enabled: bool,
    /// 直近に OS ウィンドウへ反映したタイトル。AppData の状態と差分を見て set_title。
    last_title: String,
    /// docs/plan_video.md P4: video preview window 用の第二 winit::Window
    /// および Renderer。 `AppData.preview_window_visible` が true の間
    /// だけ Some。 メインウィンドウとは独立して redraw / resize / close
    /// を受け付ける。 P5 で video frame、 P7 で composite texture を
    /// `scene` に push する経路がここに繋がる。
    preview: Option<crate::view::preview_window::PreviewWindowState>,
    /// r.md #107: Video Preview 窓の直近 geometry。起動時に `window_state.json` から
    /// 読み、閉じる直前 / 終了時に窓から取り直す。開くときの復元元で、終了時に
    /// main 窓の geometry と一緒に書き戻す。
    preview_geometry: Option<crate::window_state::PreviewGeometry>,
    /// docs/plan_video.md §3 P5: background worker thread that owns
    /// the per-source IMFSourceReader pool. The GUI thread sends
    /// decode requests via `worker.request(...)` (= non-blocking,
    /// latest-target-wins coalescing per source) and drains finished
    /// frames via `worker.drain_results()` each main-loop iteration.
    /// Replaces the previous synchronous `VideoPlaybackEngine` field
    /// — that path froze the GUI for 30-100ms per frame at 1080p60
    /// (= the user's "Stop button 5 sec freeze" pathology).
    playback_worker: crate::video_playback_worker::PreviewDecodeWorker,
    /// docs/plan_video_perf.md P4: latest decoded ring snapshot per
    /// source. Populated by `drain_preview_worker_results` from the
    /// worker's `DecodedRing` messages; consulted by
    /// `build_frame_plan` to pick the ring slot whose
    /// `target_micros` is nearest to the current playhead. Frames are
    /// not stored here directly — only `(target_micros, slot_idx)`
    /// pairs — because the actual GPU textures live in
    /// `preview.frame_textures` keyed by `(source_id, slot_idx)`.
    cached_rings: std::collections::HashMap<
        common::model::VideoSourceId,
        Vec<CachedRingSlot>,
    >,
    /// この瞬間に映すもの (`drive_video_plan` が映像の fps で組み直す)。preview と本体の
    /// 重ね表示が同じものを描く (`docs/plan_daw_screen_mv.md` P1)。
    video_plan: crate::video_compositor::FramePlan,
    /// 本体の画面に映像トラックを重ねる合成の資源 (main renderer の Device 上)。
    /// `ui_prefs.screen_overlay_visible` の間だけ `Some` (`sync_screen_overlay`)。
    screen_compositor: Option<crate::video_compositor::VideoCompositor>,
    /// `AppData::ui_ephemeral.project_generation` のうち、GPU 側の解放を
    /// 済ませた世代 (`release_project_scoped_gpu_state`)。
    released_project_generation: u64,
    /// docs/plan_video.md P5 perf: 直近に preview decode を駆動した時刻。
    /// `drive_video_plan` を `Song.video_framerate` Hz に throttle
    /// する基準。 main loop は vsync で 60fps+ 回るが、 video preview は
    /// project framerate (typically 30fps) を超えて更新する意味がないので、
    /// 余剰呼び出しを skip して同期 decode の負荷を半減する。 background
    /// worker thread (= plan §3 P5 正式設計) への移行はまだ先。
    last_preview_drive_at: Option<Instant>,
    /// Decrement-on-upload counter. While > 0 each
    /// `drain_preview_worker_results` upload emits one
    /// `tracing::info!` line with `upload_ms`. Pairs with the
    /// `VideoPlaybackEngine` per-source `timing_log_remaining` to
    /// confirm whether the 0.25x playback bottleneck sits in decode
    /// (worker side) or upload (main thread, this side).
    preview_upload_log_remaining: u32,
    /// Video Preview 窓の配置編集 (PiP / Transform の枠のドラッグ、`placement_edit`)。
    preview_editor: crate::placement_edit::PlacementEditor,
    /// 本体の窓の配置編集モード (`ui_ephemeral.placement_edit` の間だけ pointer を受ける、
    /// `docs/plan_daw_screen_mv.md` P2)。
    screen_editor: crate::placement_edit::PlacementEditor,
    /// r.md #42: GPU 復旧の状態。`None` = 正常。
    gpu_recovery: Option<GpuRecovery>,
    /// main window の render error ログのレート制限 (秒 1 行 + 抑制件数)。
    /// これが無いと別要因の恒常エラーで再びログが 6MB 級に膨らむ
    /// (実際 daw_gui.2026-08-01 は 54,043 行 / 6.4MB)。
    render_error_log: RenderErrorLog,
    /// r.md #59: GPU メモリ使用量を定期ログする最後の時刻 (`None` = まだ 1 度も出していない)。
    /// 「気付いたら GPU メモリを大量に使っていた」 を後追いできるようにするための観測点。
    last_gpu_memory_log: Option<Instant>,
    /// preview window 用の **独立した** レート制限器。
    ///
    /// main と共有すると、main が正常描画している限り毎フレーム `reset()` が走って
    /// preview 側の `last_at` が消え、抑制が完全に効かなくなる (60 行/秒)。
    /// main / preview は別々の wgpu Device を持つので片方だけ壊れる状態は構造的に
    /// あり得るため、レート制限器も窓ごとに分ける。
    preview_error_log: RenderErrorLog,
}

/// r.md #42: device lost からの復旧進行状態。
struct GpuRecovery {
    /// 消失を検出した時刻 (= [`GPU_RECOVERY_GIVEUP`] 判定の起点)。
    lost_at: Instant,
    /// 次に再試行する時刻。
    retry_at: Instant,
    /// 連続失敗回数 (backoff 段数)。
    attempts: u32,
    /// 「保存して再起動してください」 の OS ダイアログを既に出したか (1 回だけ)。
    giveup_notified: bool,
}

/// 再試行の backoff (250ms → 500ms → 1s → 2s で頭打ち)。
///
/// **無制限に毎フレーム再試行してはいけない**: present が起きないと vsync 律速が
/// 消えるので、 復旧できないまま回すと 860fps でスピンして CPU を焼き続ける
/// (実ログで 51,827 行/分)。 バッテリー駆動でファン全開になる形で顕在化する。
fn gpu_retry_backoff(attempts: u32) -> std::time::Duration {
    let ms = match attempts {
        0 => 250,
        1 => 500,
        2 => 1000,
        _ => 2000,
    };
    std::time::Duration::from_millis(ms)
}

/// この時間 GPU 復旧に失敗し続けたら、 OS ダイアログで「保存して再起動」 を促す。
///
/// 静かに再試行し続けるだけだと、 ユーザーから見て「固まったまま何も分からない」
/// (8/1 のログでは ✕ を 4 回押して諦め、 強制終了している)。 自前 UI は GPU が
/// 無いと描けないので、 **OS 側が描くメッセージボックス**で伝える。
const GPU_RECOVERY_GIVEUP: std::time::Duration = std::time::Duration::from_secs(30);

/// render error ログのレート制限器 (秒 1 行 + 抑制件数のサマリ)。
#[derive(Default)]
struct RenderErrorLog {
    last_at: Option<Instant>,
    suppressed: u32,
}

impl RenderErrorLog {
    /// 抑制間隔。 これより短い間隔で来た記録はカウントだけして出力しない。
    const INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

    /// 1 件記録する。 直近 1 秒以内に出していれば抑制し、 次に出す行へ件数を載せる。
    /// 戻り値は **実際にログを出したか** (テスト用。 production では捨ててよい)。
    fn record(&mut self, now: Instant, what: &str, err: &daw_ui_renderer::RenderError) -> bool {
        if self.last_at.is_some_and(|t| now.duration_since(t) < Self::INTERVAL) {
            self.suppressed = self.suppressed.saturating_add(1);
            return false;
        }
        self.last_at = Some(now);
        let suppressed = std::mem::take(&mut self.suppressed);
        tracing::error!(error = %err, suppressed, "{what}");
        true
    }

    /// **その窓が**正常描画できたときに抑制状態を畳む。
    ///
    /// 呼ぶのは対応する窓の成功フレームだけ (main の成功で preview 用の状態を消すと
    /// preview 側の抑制が無効化される)。
    fn reset(&mut self) {
        self.last_at = None;
        self.suppressed = 0;
    }
}

struct Runner {
    attrs: Option<WindowAttributes>,
    build_app: Option<Box<dyn FnOnce(AppEventSender) -> AppData + Send>>,
    /// `RunnerInit::script`。`resumed` で state へ移す。
    script: Option<Box<dyn RunnerScript>>,
    proxy: AppEventSender,
    /// 別スレッドから届く `AppEvent` の受け口 (`proxy_wake_up` / `about_to_wait` で drain)。
    events: AppEventReceiver,
    /// OS の file drag (winit 0.31 の DnD) を中立 event へ変換する状態。
    file_drag: FileDragTracker,
    /// 終了時の保存 (窓の geometry など) を済ませたか。`drive_shutdown` と `run` の
    /// 両方から呼ぶので 1 度きりにする。
    exit_saved: bool,
    /// r.md #106: `WM_DISPLAYCHANGE` を message hook が受けたら立つ。`new_events` が
    /// 降ろして `ensure_main_window_on_screen` を走らせる。
    display_changed: Arc<std::sync::atomic::AtomicBool>,
    state: Option<RunnerState>,
    last_tick: Instant,
    /// Diagnostic: rolling 30-frame window for main thread render rate.
    /// `render_frame` accumulates `dt` since the last tick and emits one
    /// `tracing::info!` line per ~30 frames with mean fps + max dt so we
    /// can correlate worker-decode-throughput (~1.0x source-rate by the
    /// `decode timing` logs) with the actual main-thread frame rate
    /// (= what the user sees). If main loop drops below 10 fps, that
    /// explains the 0.25x preview perception even when the worker is
    /// keeping up.
    diag_window_start: Option<Instant>,
    diag_window_count: u32,
    diag_window_max_dt: std::time::Duration,
    /// r.md #49: ステータスバーの FPS 表示用の実測窓 (開始時刻と描いた本数)。
    /// per-frame dt ではなく本数 ÷ 経過時間で出す (`render_frame` のコメント参照)。
    fps_window_start: Instant,
    fps_window_frames: u32,
    /// r.md #141: 直近の OS ファイルドラッグで出したファイル。自窓に戻ってきた file イベントを
    /// 捨てるのに使い、次の本物のマウスボタン入力で空にする (`runner/os_file_drag.rs`)。
    own_dragged_files: Vec<std::path::PathBuf>,
}

impl Runner {
    /// OS が持つ実カーソル位置 (client 座標) を synthetic `PointerMoved` として
    /// 流し込む。winit が座標を持たないイベント (file drop) や、`CursorMoved` を
    /// 伴わないイベント (フォーカス取得を伴うクリック) の直前に呼ぶ。
    /// 取得できないプラットフォームでは no-op (= 直近の cur_pos がそのまま使われる)。
    fn sync_pointer_from_os(&mut self) {
        if let Some(rs) = self.state.as_ref()
            && let Some(pos) = query_cursor_pos_in_window(rs.window.inner().as_ref())
        {
            self.dispatch_platform_event(PlatformEvent::PointerMoved(pos));
        }
    }

    /// 本体の窓の pointer 移動を配置編集へ (`docs/plan_daw_screen_mv.md` P2)。UI にもそのまま流す
    /// (hover とホイールの宛先はふだんどおり)。
    fn placement_pointer_moved(&mut self, cursor: (f32, f32)) {
        let Some(rs) = self.state.as_mut() else { return };
        if !rs.app.ui_ephemeral.placement_edit && !rs.screen_editor.is_dragging() {
            return;
        }
        let project_box = screen_project_box(rs);
        rs.screen_editor.pointer_moved(&rs.app, &self.proxy, cursor, project_box, rs.video_plan.selection.as_ref());
    }

    /// 本体の窓のボタンを配置編集が受けたら `true` (UI へ流さない)。配置編集モードの間はボタンを全部受ける
    /// (何も無い所のクリックで下の UI を動かさない)。モードを抜けた後でも、続いているドラッグは離すまで受ける。
    fn placement_pointer_button(&mut self, button: daw_ui_platform::MouseButton, state: winit::event::ElementState) -> bool {
        let Some(rs) = self.state.as_mut() else { return false };
        let pressed = state == winit::event::ElementState::Pressed;
        if !pressed && rs.screen_editor.is_dragging() {
            rs.screen_editor.pointer_released(&rs.app, &self.proxy);
            return true;
        }
        if !rs.app.ui_ephemeral.placement_edit {
            return false;
        }
        if pressed && button == daw_ui_platform::MouseButton::Left {
            let project_box = screen_project_box(rs);
            rs.screen_editor.pointer_pressed(&rs.app, &self.proxy, project_box, &rs.video_plan, true);
            rs.window.request_redraw();
        }
        true
    }

    /// Linux: pointer が本体窓の外か (押している間は外の位置も届く)。`os_file_drag` の判定に使う。
    fn note_pointer_outside(&self, x: f64, y: f64) {
        #[cfg(target_os = "linux")]
        if let Some(rs) = self.state.as_ref() {
            let size = rs.window.inner().surface_size();
            let outside = x < 0.0 || y < 0.0 || x >= f64::from(size.width) || y >= f64::from(size.height);
            crate::os_file_drag::set_main_pointer_outside(outside);
        }
        let _ = (x, y);
    }

    /// Linux: 主ボタンの押下を `os_file_drag` へ知らせる。
    fn note_pointer_button(&self, button: daw_ui_platform::MouseButton, state: winit::event::ElementState) {
        #[cfg(target_os = "linux")]
        if button == daw_ui_platform::MouseButton::Left {
            crate::os_file_drag::set_main_pointer_down(state == winit::event::ElementState::Pressed);
        }
        let _ = (button, state);
    }

    fn dispatch_platform_event(&mut self, ev: PlatformEvent) {
        let Some(state) = self.state.as_mut() else { return };
        state.input.ingest(&ev);
        match &ev {
            PlatformEvent::Resized(size) => state.renderer.resize(*size),
            // r.md #49: メインウィンドウの focus は「アプリがアクティブか」の材料。
            PlatformEvent::Focus(focused) => {
                state.app.activity.main_focused = *focused;
                state.app.sync_app_active_with_audio();
                // r.md #113: 窓が非アクティブになったら仮想鍵盤の押しっぱなしを止める。
                // winit は focus 喪失時に synthetic な key release しか送らず、 それは上で
                // 捨てている (`is_synthetic: true`) ので、 ここで明示的に全部離す。
                if !focused {
                    // 録音中なら押していたノートを確定する編集になるので event で流す。
                    state.app.handle_event(AppEvent::VirtualKeyboard(crate::event_virtual_keyboard::VirtualKeyboardEvent::ReleaseAll));
                }
            }
            _ => {}
        }
        // r.md #49: **すべての** platform event で再描画する。
        //
        // 旧実装は pointer / key / scroll / IME / modifier だけを列挙し、残り
        // (`Focus` / `PointerEntered` / `PointerLeft` / `FileHovered` /
        // `FileHoverCancelled` / `FileDropped` / `ScaleFactorChanged`) を
        // `_ => {}` に落としていた。これらは **33ms tick の無条件再描画に
        // 救われて動いていただけ**で、tick を間引くと即座に体感バグになる
        // (Alt+Tab でドラッグ表示が貼り付く / ファイルのドロップ対象ハイライトが
        // 出ない・消えない / 窓外へ出た hover が残る)。
        //
        // そもそも platform event が届くのは **自分の窓が入力を受けたとき** =
        // アプリはアクティブなので、ここで省電力の判定を挟む意味も無い。
        state.window.request_redraw();
    }

    /// r.md #49: 「今この瞬間、画面を描く意味があるか」を評価し、背景スレッドと
    /// 共有するフラグを更新して、描画すべきかを返す。
    ///
    /// 描画条件と tick レートの条件は **同じ**。再生 / 録音中は非アクティブでも
    /// 描き続けるので (`should_keep_rendering`)、`on_tick` に同居する曲末の
    /// 自動停止判定・オートメーション録音の分解能・再生追従スクロールも自動的に
    /// 30Hz を保つ。
    fn refresh_activity(state: &mut RunnerState, now: Instant) -> bool {
        // r.md #61: WNDPROC (= `WM_QUERYENDSESSION`) は `AppData` を借用できないので、
        // 「未保存か」をここでミラーしておく (`activity.awake` と同じ idiom)。
        #[cfg(windows)]
        crate::session_end::set_dirty(state.app.any_tab_dirty());
        let keep = state.app.should_keep_rendering(now);
        state
            .app
            .activity
            .awake
            .store(keep, std::sync::atomic::Ordering::Release);
        keep
    }
}

impl Runner {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        let mut attrs = self.attrs.take().expect("WindowAttributes 既に消費");
        // r.md #106: 保存位置がいまのモニタ構成で画面外なら作る前に主モニタへ寄せる
        // (作ってから動かすと一瞬画面外に出てから戻る)。
        super::window_placement::place_attrs_on_screen(&mut attrs, event_loop);
        let window = event_loop
            .create_window(attrs)
            .expect("create_window 失敗");
        let window: Arc<dyn winit::window::Window> = Arc::from(window);
        let dwin = Arc::new(WinitWindow::new(window));
        let renderer = Renderer::new(dwin.clone()).expect("Renderer::new");

        // `with_window` で `set_cursor_request` callback を `WindowBackend::set_cursor`
        // に自動接続する。これが無いと widget 内の `Ui::set_cursor` 要求が OS まで
        // 届かず、ピアノロール / アレンジビューの hover / drag でカーソル形状が
        // 変わらない。
        // undo は daw_gui の SongDoc snapshot が SSoT (lib 側 undo は S4a で撤去)。
        let mut ui = UiHost::<AppData>::with_window(dwin.clone())
            .with_shortcut_map(daw_shortcut_map())
            .with_clipboard(ArboardClipboard::new());
        // r.md #103: 汎用 widget の文字サイズをアプリの読み出し文字 (12px) に揃える。
        ui.set_control_font_size(crate::theme::CONTROL_FONT_PX);

        let build_app = self.build_app.take().expect("build_app 既に消費");
        let app = build_app(self.proxy.clone());
        // native file dialog の owner / プラグインのエディタ窓の owner にするため、本体窓の OS の handle を
        // AppData へ渡す (`crate::os_window::OsWindow`)。
        let mut app = app;
        app.ui_ephemeral.main_window = dwin.native_window_id().and_then(crate::os_window::OsWindow::from_raw);
        // r.md #61: winit は WM_QUERYENDSESSION / WM_ENDSESSION を扱わないので、
        // メインウィンドウの WNDPROC を差し替えて自分で拾う (Windows の
        // サインアウト / シャットダウンでも未保存確認と graceful teardown を通す)。
        #[cfg(windows)]
        if let Some(main) = app.ui_ephemeral.main_window {
            crate::session_end::install(main.hwnd(), self.proxy.clone());
        }
        // Linux は終了シグナル (SIGTERM / SIGINT / SIGHUP) を同じ終了シーケンスへ流す。
        #[cfg(target_os = "linux")]
        crate::session_end::install(self.proxy.clone());

        // r.md #107: preview 窓の復元元。main 窓と同じファイルから読む (main の分は
        // `main.rs` が起動時に `WindowAttributes` へ焼き込み済み)。
        let preview_geometry = app
            .ui_prefs
            .app_dirs
            .as_ref()
            .and_then(|d| crate::window_state::load(d.window_state()))
            .and_then(|s| s.preview);
        self.state = Some(RunnerState {
            script: self.script.take(),
            _main_export: crate::view::main_export::attach(&dwin, &mut app),
            window: dwin,
            renderer,
            ui,
            app,
            scene: Scene::new(),
            input: InputAccumulator::new(),
            ime_enabled: false,
            last_title: "daw_01".to_string(),
            preview: None,
            preview_geometry,
            playback_worker: crate::video_playback_worker::PreviewDecodeWorker::new(),
            cached_rings: std::collections::HashMap::new(),
            video_plan: crate::video_compositor::FramePlan::default(),
            screen_compositor: None,
            released_project_generation: 0,
            last_preview_drive_at: None,
            // 60 uploads ≈ 2 seconds at 30fps preview, mirroring the
            // per-decode log budget in `VideoPlaybackEngine`.
            preview_upload_log_remaining: 60,
            preview_editor: crate::placement_edit::PlacementEditor::default(),
            screen_editor: crate::placement_edit::PlacementEditor::default(),
            gpu_recovery: None,
            render_error_log: RenderErrorLog::default(),
            preview_error_log: RenderErrorLog::default(),
            last_gpu_memory_log: None,
        });
    }

    /// r.md #42: `ControlFlow::WaitUntil` で予約した GPU 復旧の再試行時刻に到達したら
    /// 再試行する。 winit は `WaitUntil` の期限到来を `new_events(ResumeTimeReached)` で
    /// 通知するので、 ここが「復旧リトライを時間駆動で回す」 唯一の入口。
    fn new_events(&mut self, event_loop: &dyn ActiveEventLoop, _cause: winit::event::StartCause) {
        // r.md #106: モニタが減って窓が画面外に取り残されたら主モニタへ戻す。
        if self.display_changed.swap(false, std::sync::atomic::Ordering::AcqRel)
            && let Some(state) = self.state.as_ref()
        {
            super::window_placement::ensure_window_on_screen(state.window.inner().as_ref());
            if let Some(p) = state.preview.as_ref() {
                super::window_placement::ensure_window_on_screen(p.window.inner().as_ref());
            }
        }
        let due = self
            .state
            .as_ref()
            .and_then(|s| s.gpu_recovery.as_ref())
            .is_some_and(|r| Instant::now() >= r.retry_at);
        if due {
            self.attempt_gpu_recovery(event_loop);
        }
        // r.md #61: 終了シーケンスの待ちも `WaitUntil` 駆動。子プロセスの exit は
        // イベントを伴わない (pipe が閉じても shutdown 中は `ChildDisconnected` を
        // 合成しない) ので、時間で必ず起きるこの口が無いと期限まで固まる。
        self.drive_shutdown(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // docs/plan_video.md P4: events from the preview window are
        // dispatched separately — we don't want main window input
        // accumulators or AppData edit-paths to receive pointer / key
        // events that happened over the preview surface.
        let is_preview = self
            .state
            .as_ref()
            .and_then(|s| s.preview.as_ref())
            .map(|p| p.window_id() == window_id)
            .unwrap_or(false);
        if is_preview {
            self.handle_preview_window_event(event);
            return;
        }
        // OS の file drag は `FileDragTracker` が中立 event にする。位置は drag の event が運ぶ
        // (drag 中は OS が pointer を握るので `PointerMoved` は来ない。r.md #66)。
        let mut drag_events = Vec::new();
        if self.file_drag.handle(event_loop, &event, |ev| drag_events.push(ev)) {
            self.dispatch_file_drag_events(drag_events);
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                tracing::info!("window close requested");
                // r.md #61: ✕ / Alt+F4 / システムメニュー / タスクバーはすべて
                // ここに来る (winit の win32 backend が WM_CLOSE をこの 1 つに
                // 畳む)。未保存変更があれば確認モーダルを開いて終了を保留し、
                // 無ければ即シャットダウンシーケンスに入る。
                if let Some(state) = self.state.as_mut() {
                    state.app.handle_event(AppEvent::Quit(crate::shutdown::QuitRequest::USER));
                }
                self.drive_shutdown(event_loop);
            }
            WindowEvent::SurfaceResized(size) => {
                self.dispatch_platform_event(PlatformEvent::Resized(PhysicalSize {
                    width: size.width,
                    height: size.height,
                }));
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.dispatch_platform_event(PlatformEvent::ScaleFactorChanged(scale_factor));
            }
            WindowEvent::PointerMoved { position, primary: true, .. } => {
                self.note_pointer_outside(position.x, position.y);
                self.placement_pointer_moved((position.x as f32, position.y as f32));
                self.dispatch_platform_event(PlatformEvent::PointerMoved(PhysicalPosition {
                    x: position.x,
                    y: position.y,
                }));
            }
            // 0.31 は Entered の後に Moved を送らない。Entered の位置を Moved として流す。
            WindowEvent::PointerEntered { position, primary: true, .. } => {
                // 自分の OS ドラッグが終わって pointer が窓に戻った: 以後の file drag は他のアプリのもの。
                self.own_dragged_files.clear();
                self.dispatch_platform_event(PlatformEvent::PointerEntered);
                self.dispatch_platform_event(PlatformEvent::PointerMoved(PhysicalPosition {
                    x: position.x,
                    y: position.y,
                }));
            }
            WindowEvent::PointerLeft { primary: true, .. } => {
                if let Some(rs) = self.state.as_mut() {
                    rs.screen_editor.pointer_left();
                }
                self.dispatch_platform_event(PlatformEvent::PointerLeft);
            }
            WindowEvent::PointerButton { state, button, primary: true, .. } => {
                let Some(button) = map_button_source(&button) else { return };
                if self.placement_pointer_button(button, state) {
                    return;
                }
                self.own_dragged_files.clear();
                self.note_pointer_button(button, state);
                self.sync_pointer_from_os();
                self.dispatch_platform_event(PlatformEvent::PointerInput {
                    button,
                    state: map_state(state),
                });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(delta) = map_scroll(delta) {
                    self.dispatch_platform_event(PlatformEvent::Scroll(delta));
                }
            }
            WindowEvent::Focused(f) => {
                self.dispatch_platform_event(PlatformEvent::Focus(f));
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.dispatch_platform_event(PlatformEvent::ModifiersChanged(map_modifiers(&mods)));
            }
            WindowEvent::Ime(ime) => match ime {
                WinitIme::Preedit(text, cursor) => {
                    self.dispatch_platform_event(PlatformEvent::ImePreedit { text, cursor });
                }
                WinitIme::Commit(text) => {
                    self.dispatch_platform_event(PlatformEvent::ImeCommit(text));
                }
                // Enabled / Disabled / DeleteSurrounding は状態遷移を別途管理しているので通知しない。
                _ => {}
            },
            // r.md #107: `is_synthetic` = winit がフォーカス移動時に「いま押されている
            // キー」を合成した press / release。F12 で preview を開くと、まだ F12 を
            // 押している間に preview へフォーカスが移り、preview 側に合成 press が届く
            // (→ 転送すると toggle が二度走って開いた瞬間に閉じる)。逆向き (preview を
            // 閉じて main にフォーカスが戻る) も同じ。実キーだけを shortcut に流す。
            WindowEvent::KeyboardInput { is_synthetic: true, .. } => {}
            WindowEvent::KeyboardInput { event, .. } => {
                // ShortcutMap への dispatch は library 側 (UiHost::frame) が処理し、
                // root.rs::build_root の末尾で `ui.take_shortcut(name)` で消費する。
                // ここでは PlatformEvent::Keyboard に変換するだけ (auto-repeat も通す)。
                self.dispatch_platform_event(PlatformEvent::Keyboard(map_key_event(&event)));
            }
            WindowEvent::RedrawRequested => {
                let request_more = self.render_frame(event_loop);
                // r.md #141: このフレームでアレンジ widget が OS ファイルドラッグを予約していれば行う。
                self.run_pending_os_file_drag(event_loop);
                if request_more
                    && let Some(rs) = self.state.as_ref()
                {
                    rs.window.request_redraw();
                }
                // r.md #61: 「保存して終了」の同期保存など、この frame の
                // `ui.frame` 内で終了シーケンスが始まることがある。`render_frame`
                // は `state` を borrow するので、手放したここで 1 段進める。
                self.drive_shutdown(event_loop);
            }
            _ => {}
        }
    }

    /// EventLoop 終了直前 (= 通常 close 経路、 process kill 以外)。winit 0.31 に `exiting` は
    /// 無いので、`drive_shutdown` の `exit()` の直前と、`run_app` が `Err` で戻った後の
    /// 2 箇所から呼ぶ (1 度きり)。
    /// メインウィンドウの geometry を `%LOCALAPPDATA%\daw_01\window_state.json`
    /// に永続化して次回起動で復元する。 失敗は log のみ (起動を妨げない)。
    fn save_state_on_exit(&mut self) {
        if std::mem::replace(&mut self.exit_saved, true) {
            return;
        }
        // r.md #61: WNDPROC の差し替えと ShutdownBlockReason を先に外す
        // (窓が消えた後では触れない)。
        #[cfg(windows)]
        crate::session_end::uninstall();
        let Some(state) = self.state.as_ref() else { return };
        // r.md #107: preview が開いたまま終了したら、その窓のいまの geometry を保存する
        // (閉じてから終了した場合は閉じる直前に取った値が `preview_geometry` に残る)。
        let preview = state
            .preview
            .as_ref()
            .and_then(|p| super::window_placement::preview_geometry_of(p.window.inner().as_ref()))
            .or(state.preview_geometry);
        super::window_placement::save_main_window_state(
            &state.window,
            state.app.ui_prefs.app_dirs.as_ref(),
            preview,
        );
    }
}

impl Runner {
    /// r.md #61: 終了シーケンスを 1 段進める。**終了に関する唯一の口**。
    ///
    /// 旧実装は「`should_quit` を見て `on_shutdown()` + `exit()`」の 2 行が
    /// `quit_if_requested` と `render_frame` の 2 箇所にコピーされていた
    /// (借用都合で helper を介せなかった)。ここに一本化する。
    ///
    /// - `Draining` … 子の exit を観測 (`poll_shutdown`)。まだなら
    ///   `ControlFlow::WaitUntil(deadline)` を張って期限で必ず起き直し、
    ///   再描画を要求して「終了処理中…」の経過表示を回す。
    /// - `Finished` … `event_loop.exit()`。cleanup (recovery file 削除) は
    ///   `begin_shutdown` が済ませている。
    /// - `Running` … no-op (close 確認をキャンセルした場合など)。
    fn drive_shutdown(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(state) = self.state.as_mut() else { return };
        if !state.app.shutdown.is_shutting_down() {
            return;
        }
        state.app.poll_shutdown();
        if state.app.shutdown.is_finished() {
            if let Some(msg) = state.app.shutdown_forced_message() {
                tracing::warn!(message = %msg, "shutdown fell back to the backstop");
            }
            self.save_state_on_exit();
            event_loop.exit();
            return;
        }
        // まだ待っている。期限で起き直す予約 + 経過表示のための再描画。
        if let Some(deadline) = state.app.shutdown.deadline() {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(
                deadline.min(Instant::now() + SHUTDOWN_TICK),
            ));
        }
        state.window.request_redraw();
    }

    /// r.md #42: device lost を検出した。 復旧シーケンスを開始する (既に進行中なら no-op)。
    fn begin_gpu_recovery(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(state) = self.state.as_mut() else { return };
        if state.gpu_recovery.is_some() {
            return;
        }
        let now = Instant::now();
        tracing::warn!("gpu device lost — 復旧を開始します");
        state.app.ui_ephemeral.status_message = "GPU を再初期化しています…".into();
        state.gpu_recovery = Some(GpuRecovery {
            lost_at: now,
            retry_at: now,
            attempts: 0,
            giveup_notified: false,
        });
        self.attempt_gpu_recovery(event_loop);
    }

    /// GPU 資産を作り直す 1 回の試行。 成功したら復旧状態を畳んで再描画を要求し、
    /// 失敗したら backoff して `ControlFlow::WaitUntil` で次を予約する。
    fn attempt_gpu_recovery(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(state) = self.state.as_mut() else { return };
        let Some(recovery) = state.gpu_recovery.as_mut() else { return };
        let now = Instant::now();

        // preview window も **同時に** 作り直す。 GPU リセットは両方の device を殺すので、
        // main だけ復旧して preview を放置すると preview 側だけ固まり続ける。
        // OS ウィンドウ自体は残す (位置とサイズを保つ / ちらつかせない)。
        // 片方だけ成功した状態で再試行が来ることがあるので、 既に生きている方は触らない。
        let preview_result = match state.preview.as_mut() {
            Some(p) if !p.renderer.is_live() => p.recreate_gpu(),
            _ => Ok(()),
        };
        let main_result = if state.renderer.is_live() {
            Ok(())
        } else {
            let r = state
                .renderer
                .recreate()
                .map_err(|e| format!("Renderer::recreate: {e}"));
            // 重ね表示の texture / 効果エンジンは旧 device のもの。画像は下の
            // `rebuild_gpu_derived_caches` が、動画フレームは次の decode が戻す。
            if r.is_ok()
                && let Some(screen) = state.screen_compositor.as_mut()
            {
                screen.forget_gpu();
            }
            r
        };

        if let (Ok(()), Ok(())) = (&preview_result, &main_result) {
            // 粗粒度描画キャッシュに旧世代の TextureHandle が焼き込まれているので必ず捨てる。
            // これを忘れると build も test も clippy も通るのに絵だけ欠ける。
            state.ui.invalidate_scene_cache();
            // GPU 上にしか無かった派生データ (動画サムネイル / 画像) をディスクから再構築。
            state.app.rebuild_gpu_derived_caches();
            state.app.ui_ephemeral.status_message = "GPU を再初期化しました".into();
            state.gpu_recovery = None;
            state.render_error_log.reset();
            state.preview_error_log.reset();
            state.window.request_redraw();
            if let Some(p) = state.preview.as_ref() {
                p.window.request_redraw();
            }
            event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
            tracing::info!("gpu recovered");
            return;
        }

        for e in [preview_result.err(), main_result.err()].into_iter().flatten() {
            tracing::warn!(error = %e, attempts = recovery.attempts, "gpu 再初期化に失敗");
        }
        recovery.attempts = recovery.attempts.saturating_add(1);
        let backoff = gpu_retry_backoff(recovery.attempts);
        recovery.retry_at = now + backoff;

        // 30 秒失敗し続けたら OS ダイアログで伝える (自前 UI は GPU が無いと描けない)。
        if !recovery.giveup_notified && now.duration_since(recovery.lost_at) >= GPU_RECOVERY_GIVEUP {
            recovery.giveup_notified = true;
            spawn_gpu_giveup_dialog(state.app.ui_ephemeral.main_window);
        }
        state.app.ui_ephemeral.status_message =
            "GPU を再初期化しています… (応答がありません)".into();
        event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(
            now + backoff,
        ));
    }

    fn render_frame(&mut self, event_loop: &dyn ActiveEventLoop) -> bool {
        // docs/plan_video.md P4: sync the preview window lifecycle
        // with `AppData.preview_window_visible` BEFORE everything
        // else — creating the window requires an ActiveEventLoop which
        // is only available here, and destroying it has to happen
        // before we lock other parts of state.
        self.sync_preview_window(event_loop);

        let Some(state) = self.state.as_mut() else { return false };
        Self::sync_screen_overlay(state);
        let now = Instant::now();
        // この frame の overlay / clip スピナー / engine 未接続判定が
        // すべて同じ時刻を読むよう、frame 冒頭で 1 度だけ確定する (5s 境界の食い違い回避)。
        state.app.ui_ephemeral.frame_now = now;
        let dt = now.duration_since(self.last_tick);
        self.last_tick = now;

        // resource monitor (r.md #3): GUI の実フレームレートを AppData へ。
        // status bar 常駐メーターと詳細パネルが読む。
        //
        // r.md #49: **1 フレームごとの dt からではなく、一定時間の実測本数から出す**。
        // 描画がイベント駆動になると dt の分布が二極化する (連続描画中は 16ms、
        // アイドル明けは数秒) ため、per-frame dt を EMA に入れる方式は破綻する:
        // - そのまま入れる → アイドル明けの 1 サンプルで表示が 0 付近まで落ちる
        // - 長い dt を捨てる → **短い側だけが残って EMA が上に暴走する**
        //   (実測 3.9fps のとき 126fps と表示された。2026-08-15 実機検証)
        //
        // 本数 ÷ 経過時間なら、どちらの regime でも「秒間何枚描いたか」をそのまま
        // 表す。アイドル中に低い値が出るのは嘘ではなく、まさに省電力が効いている証拠。
        // r.md #49: この frame を描く意味があるかを **ui.frame の前に** 決める。
        //
        // daw-ui の `UiHost::frame` は末尾で自動 `request_redraw` を呼ぶ。発火条件には
        // **widget 発の継続アニメ要求** (レベルメーターの減衰 / peak hold) が含まれ、
        // widget は自分が見えているかを知らないので、非アクティブでも要求を出し続ける。
        // これを塞がないと、こちらのゲートを迂回して 60fps で回り続ける
        // (実際、停止 + 非アクティブでメーターが落ち切るまで 8 秒間 60fps だった。
        //  2026-08-15 実機検証)。
        let keep = Self::refresh_activity(state, now);
        state.ui.set_redraw_suppressed(!keep);

        const FPS_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
        if keep {
            self.fps_window_frames = self.fps_window_frames.saturating_add(1);
            let fps_elapsed = now.duration_since(self.fps_window_start);
            if fps_elapsed >= FPS_WINDOW {
                state.app.ipc.metrics.fps =
                    self.fps_window_frames as f32 / fps_elapsed.as_secs_f32();
                self.fps_window_frames = 0;
                self.fps_window_start = now;
            }
        } else {
            // 省電力に入るこの frame が「最後に描かれた絵」として残る。実測 0fps
            // なのに直前の 60 が焼き付くと、止まっている画面が「60fps 出ている」と
            // 読めてしまうので、ここで 0 に畳んでから描く。
            state.app.ipc.metrics.fps = 0.0;
            self.fps_window_frames = 0;
            self.fps_window_start = now;
        }

        // Diagnostic: emit a summary every 30 render frames so we can
        // see whether the main thread loop matches worker decode
        // throughput. If main fps drops below 10, the user's "0.25x"
        // preview perception is explained: the worker delivers frames
        // at 1x but the main loop only paints them at 10Hz.
        if self.diag_window_start.is_none() {
            self.diag_window_start = Some(now);
        }
        self.diag_window_count = self.diag_window_count.saturating_add(1);
        if dt > self.diag_window_max_dt {
            self.diag_window_max_dt = dt;
        }
        if self.diag_window_count >= 30 {
            let elapsed_ms = self
                .diag_window_start
                .map(|s| now.duration_since(s).as_millis() as u64)
                .unwrap_or(0);
            let fps = if elapsed_ms > 0 {
                self.diag_window_count as f64 * 1000.0 / elapsed_ms as f64
            } else {
                0.0
            };
            let max_dt_ms = self.diag_window_max_dt.as_millis() as u64;
            let mean_dt_ms = elapsed_ms / self.diag_window_count as u64;
            // r.md #16: 再生 / lip-sync / synth アニメ中は毎 frame 再描画するので
            // これは ~2 行/秒で既定ログを埋める。 debug へ降格し (RUST_LOG=debug で
            // 復活)、 info の既定ログには出さない。
            tracing::debug!(
                frames = self.diag_window_count,
                elapsed_ms,
                fps = format!("{fps:.1}"),
                mean_dt_ms,
                max_dt_ms,
                "main render fps"
            );
            self.diag_window_start = Some(now);
            self.diag_window_count = 0;
            self.diag_window_max_dt = std::time::Duration::ZERO;
        }

        // r.md #42: GPU 消失中は GPU を触る処理を全部飛ばす。 `ui.frame` は下で通常どおり
        // 走らせるので、 Space / 保存 / 終了は効き続ける (= 消失中の唯一の救い)。
        // ここで staging を drain してしまうと、 死んだ store へ upload して CPU 側の
        // 元データだけ失う (「GPU が SSoT」 設計の裏返し) ので必ず gate する。
        let gpu_live = state.renderer.is_live();
        let mut device_lost = !gpu_live;

        if gpu_live {
            // 別プロジェクトに切り替わったら GPU 側の Song スコープ状態も捨てる。
            // handle で表現できない preview 側 (frame textures / decode ring) を
            // 世代印で破棄する経路 (main renderer のテクスチャは下の破棄予約が担当)。
            Self::release_project_scoped_gpu_state(state);
            // AppData 側で参照を捨てた main renderer の texture を実際に解放する
            // (AppData は Renderer を持てないので破棄予約経由。upload の **前**に流して
            // 解放と確保の順序を固定する)。
            Self::drain_texture_destroys(&mut state.app, &mut state.renderer);

            // docs/plan_video.md P3.5: drain pending video thumbnail
            // uploads BEFORE this frame's `ui.frame()` so the arrangement
            // view can read the resulting `TextureHandle` immediately.
            // First frame after import shows the thumbnail with one
            // frame's latency (= imports landing during a frame are
            // queued for the next frame's drain).
            Self::drain_video_thumbnail_uploads(&mut state.app, &mut state.renderer);
            // 画像も同じ frame で main / preview 双方へ upload する (preview の有無に
            // 依らず arrangement のサムネイルが出るように)。
            Self::drain_image_uploads(state);

            // P5: drive playback decode + upload into the preview
            // window's frame_texture. When the playhead lands inside a
            // video clip, decode the corresponding source_micros frame
            // and re-upload; otherwise clear so the placeholder shows.
            if state.preview.is_some() || state.screen_compositor.is_some() {
                Self::drive_video_plan(state);
            }

            // preview 窓はここでは描かず、再描画を頼むだけにする。描くのは preview 自身の
            // `RedrawRequested` (`handle_preview_window_event`) だけ。winit (Wayland) は
            // `request_redraw` を compositor の frame callback で間引くので、preview が
            // 隠れている (タイル型 WM で同じフレームの裏に回る等) 間は描画そのものが来ない。
            // ここで直接 `render` すると、frame callback の来ない surface で FIFO の acquire が
            // 待たされ、main のフレームごと止まる。描く中身 (合成レイヤー / 動画フレーム) は
            // 上の `drive_video_plan` が runner の state に置いてあるので、遅れて描いても
            // そのときの最新が出る。同じ要求は 1 回の `RedrawRequested` に畳まれる (r.md #49 の
            // 「main の 1 フレームに preview を 2 回描く」は起きない)。
            //
            // device lost の検出: preview の `render` が lost を見ると `is_live` が false になる
            // (renderer の lost フラグ)。preview 側はそこで main の再描画を頼むので、次の main の
            // フレームがここで拾って復旧を始める。
            if let Some(preview) = state.preview.as_ref() {
                if preview.renderer.is_live() {
                    preview.window.request_redraw();
                } else {
                    device_lost = true;
                }
            }
        }

        let screen = state.renderer.size();
        state.scene.clear();
        let input = state.input.take_input();

        // r.md #48: テーマの SSoT は `AppData.theme`。 UiHost へは **毎フレーム無条件に**
        // 同じ Arc を流し込む (同一なら no-op)。 こうしておけば「テーマを変えたのに
        // push し忘れた」 が構造的に起きない。 変化したフレームだけ描画キャッシュを捨てる —
        // `with_widget_node` の input_hash にも `HeavyCtx::cached` の viewport_key にも色は
        // 入っておらず、色は描画コマンドに焼き込まれて Scenegraph に残るため、捨てないと
        // アレンジ / ピアノロールだけ旧テーマの色で固まる。
        if state.ui.set_palette(state.app.theme.core.clone()) {
            state.ui.invalidate_scene_cache();
        }

        // r.md #71 (プラグインのコピー / 移動): view が積んだ **解決済み shortcut 名** を
        // 次フレームの shortcut layer へ注入する (右クリックメニューの「貼り付け」等)。
        // 着地点は Ctrl+V を押したときと完全に同一経路になり、 paste の実装が
        // 2 本に割れない (r.md #36 の `EditorKey` 転送と同じ idiom)。
        for name in std::mem::take(&mut state.app.ui_ephemeral.pending_shortcut_injections) {
            state.ui.inject_shortcut(name);
        }

        // r.md #113: 仮想鍵盤が開いている間だけ、 鍵盤のキーを shortcut 層より前で横取り
        // する。 テーマと同じく **毎フレーム無条件に** 宣言し直す (開閉と宣言がずれない)。
        state.ui.set_key_grab(
            state
                .app
                .virtual_keyboard
                .open
                .then(crate::virtual_keyboard::grab_keys)
                .into_iter()
                .flatten(),
        );

        state.ui.frame_with_fonts(
            &mut state.app,
            &mut state.scene,
            screen,
            input,
            state.renderer.font_system_mut(),
            |app, ui| {
                crate::view::root::build_root(app, ui, screen);
            },
        );

        // undo bracket の寿命回収 (`view::scrub_gesture`): このフレームで所有者が
        // 自分を描き直さなかった (= 欄が画面から消えた) なら gesture を閉じる。
        // ここに置くのは、view の Edit が全部適用され終わった直後で、かつ
        // `flush_song_sync` より前 — 閉じる側の副作用 (変調の割り当て確定など) も
        // このフレームの LoadSong に載る。
        crate::view::scrub_gesture::sweep(&mut state.app);

        // 映像トラックを UI の上に重ねる (`docs/plan_daw_screen_mv.md` P1)。UI の後に push するので
        // 最前面に出て、入力は UI の widget にそのまま届く (= クリックは素通し)。
        if gpu_live && let Some(compositor) = state.screen_compositor.as_mut() {
            let composites = compositor.resolve(&state.video_plan);
            let res = state.video_plan.project_resolution;
            let project_box = crate::video_compositor::aspect_fit_rect(
                (screen.width as f32, screen.height as f32),
                (res.0 as f32, res.1 as f32),
            );
            compositor.draw(&mut state.renderer, &mut state.scene, &composites, &state.video_plan, project_box);
            // 配置編集モード: 書き出される範囲の外周と、選択の枠とハンドル。
            if state.app.ui_ephemeral.placement_edit {
                let daw = &state.app.theme.daw;
                crate::placement_edit::draw_canvas_frame(&mut state.scene, project_box, daw);
                crate::placement_edit::draw_selection(&mut state.scene, &state.video_plan, project_box, daw);
            }
        }

        // 子プロセス sync の pull 一本化 (docs/plan_arch_refactor.md §7.5): この frame の
        // user_event dispatch と ui.frame 内の view Edit がすべて適用された後・render の
        // 直前に 1 回だけ flush する。 flush_song_sync は epoch 差 (edit_epoch !=
        // last_synced_epoch) を見て変化時のみ LoadSong を送るので、 1 frame 内の複数編集
        // (scrub / MIDI-CC flood 等) は 1 回の LoadSong に構造的に coalesce される。
        // `docs/plan_project_tabs.md` §5.4: 背景タブも回す (各タブが自分の epoch を持つ)。
        state.app.flush_all_song_sync();
        // 画面での編集 (セルを置いた / 消した / 色を替えた) を Launchpad の LED へ。
        state.app.sync_surfaces();

        // (r.md #61) 「保存して終了」(同期保存) /「保存せず終了」 はこの frame の
        // `ui.frame` 内で Edit が適用されて終了シーケンスを始める。完了判定
        // (= 子の exit 待ち) は `drive_shutdown` 一本に集約したので、ここでは
        // 何もしない — `state` の borrow を手放した `RedrawRequested` の末尾で
        // 1 段進める。

        if gpu_live {
            match state.renderer.render(&state.scene) {
                Ok(()) => state.render_error_log.reset(),
                Err(e) if e.is_device_lost() => device_lost = true,
                Err(e) => {
                    state.render_error_log.record(now, "render error", &e);
                }
            }
            Self::log_gpu_memory_periodically(state, now);
        }

        // タイトル差分反映: "<*>プロジェクト名" (= アクティブなタブ)。未保存変更があれば
        // 先頭に * を付ける。 dirty は epoch 比較 O(1) なので毎フレーム読んでよい。
        let new_title = state.app.window_title();
        if new_title != state.last_title {
            state.window.set_title(&new_title);
            state.last_title = new_title;
        }

        // plugin 追加 → load 完了で queue された GUI auto-open 要求を処理する (#6)。
        // window 生成を frame loop に置くことで headless test では window を作らない。
        state.app.drain_pending_gui_opens();
        state.app.sync_all_plugin_editor_titles(); // 表示名 / プロジェクト名が変わった窓だけタイトルを送り直す
        state.app.sync_device_scopes(); // r.md #129: 開いている EQ Par のスペクトラム要求 (差分だけ送る)

        // IME 差分反映。
        match (state.ime_enabled, state.ui.ime_request()) {
            (false, Some(area)) => {
                state.window.set_ime_allowed(true);
                state.window.set_ime_cursor_area(
                    f64::from(area.x),
                    f64::from(area.y),
                    f64::from(area.w),
                    f64::from(area.h),
                );
                state.ime_enabled = true;
            }
            (true, Some(area)) => {
                state.window.set_ime_cursor_area(
                    f64::from(area.x),
                    f64::from(area.y),
                    f64::from(area.w),
                    f64::from(area.h),
                );
            }
            (true, None) => {
                state.window.set_ime_allowed(false);
                state.ime_enabled = false;
            }
            (false, None) => {}
        }

        // r.md #42: device lost を検出したらここで復旧を開始する (`state` の borrow を
        // 手放してから呼ぶ必要があるので frame 末尾)。
        if device_lost {
            self.begin_gpu_recovery(event_loop);
            // 復旧は `ControlFlow::WaitUntil` の backoff で駆動する。 ここで継続 redraw を
            // 要求すると present しないまま毎フレーム回り、 860fps でスピンして CPU を
            // 焼き続ける (実ログで 51,827 行/分)。
            return false;
        }

        // 再生中に加え、VOICEVOX 合成/口パク生成中も連続再描画を要求して
        // クリップ上スピナー + 全体オーバーレイを回す。engine 未接続が確定したら
        // `voicevox_animating` が false を返すので static 警告表示で再描画は止まる
        // (CPU/GPU を回し続けない)。overlay 描画と同じ `now` (= frame_now) を使う。
        //
        // r.md #49: 省電力中は継続要求そのものを打ち切る。`keep` は frame 冒頭で
        // 確定した値をそのまま使う (自動 redraw の抑止と同じ判断でなければ、
        // 「抑止したのに継続要求は出す」ような食い違いが生まれる)。
        //
        // frame 中に再生が始まった場合は `user_event` 側の `AppEvent::Play` 処理が
        // 改めて `refresh_activity` して redraw を要求するので取りこぼさない。
        //
        // r.md #51: 「走っているか」は `should_keep_rendering` と同じ
        // `transport_rolling()` で判定する (述語を 2 つ持たない)。
        let state = self.state.as_ref().expect("render_frame 内で state は生存");
        keep && (state.app.transport_rolling() || state.app.voicevox_animating(now))
    }

    /// docs/plan_video.md P4: keep the preview window in sync with
    /// `AppData.preview_window_visible`. Called once per frame from
    /// `render_frame`. Creating the window requires an
    /// `&ActiveEventLoop`, which is only available inside winit
    /// callbacks — `render_frame` is reached via `RedrawRequested`
    /// (a window_event with an active loop), so we pass the loop
    /// through.
    fn sync_preview_window(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let visible = state.app.ui_prefs.preview_window_visible;
        match (visible, state.preview.is_some()) {
            (true, false) => {
                // main window を owner として渡して preview を main の従属窓に (Windows: owned window /
                // Linux: `WM_TRANSIENT_FOR`)。owner の常に前面、 owner 最小化で一緒に最小化、 タスクバー
                // にも乗らない (= MV プレビュー用の従属ウィンドウ動作)。
                match crate::view::preview_window::PreviewWindowState::create(
                    event_loop,
                    state.app.cur.song_doc.song().video_resolution,
                    state.app.ui_ephemeral.main_window,
                    state.window.inner().as_ref(),
                    state.preview_geometry,
                ) {
                    Ok(p) => {
                        // Immediately request a redraw so the placeholder
                        // appears without waiting for the next OS event.
                        p.window.request_redraw();
                        state.preview = Some(p);
                        // r.md #42: 画像の CPU staging は main への upload 時に捨てている
                        // (メモリ SSoT はディスク) ので、後から開いた preview は自前の
                        // texture を持っていない。ディスクから staging を作り直す
                        // (冪等: 既に staging 済みなら job は積まれない)。
                        // preview を閉じて開き直したときにも同じ経路で復元される。
                        state.app.begin_asset_decode("プレビュー用の画像を読込中");
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "preview window create failed");
                        state.app.ui_prefs.preview_window_visible = false;
                        state.app.ui_ephemeral.status_message =
                            format!("Video preview の作成に失敗: {e}");
                    }
                }
            }
            (false, true) => {
                // r.md #107: 閉じる直前の geometry を次に開くとき / 終了時の保存に使う。
                if let Some(g) = state
                    .preview
                    .as_ref()
                    .and_then(|p| super::window_placement::preview_geometry_of(p.window.inner().as_ref()))
                {
                    state.preview_geometry = Some(g);
                }
                // Dropping `PreviewWindowState` releases the wgpu
                // Renderer first (struct field order) then the Arc
                // chain — winit closes the OS window when the last
                // Arc<Window> reference drops.
                state.preview = None;
                // r.md #49: 無くなった窓はアクティブではない。閉じた瞬間に
                // focus が付いていると true のまま固着し、二度と省電力に入れない。
                state.app.activity.preview_focused = false;
                state.app.sync_app_active_with_audio();
            }
            _ => {}
        }
    }

    /// docs/plan_video.md §3 P5: drive multi-clip playback for the
    /// preview window via the background decode worker.
    ///
    /// Each call:
    ///   1. Drains any decoded frames the worker has finished since
    ///      last cycle and uploads them into per-source GPU textures.
    ///   2. Computes the currently-active source list at the playhead.
    ///   3. Sends a decode request to the worker for each active
    ///      source (= latest-target-wins coalescing inside the worker).
    ///   4. Builds the composite layer list from whatever textures
    ///      are currently in `preview.frame_textures` — that's the
    ///      newest decoded frame per source, possibly slightly behind
    ///      the playhead if the worker hasn't caught up yet. The user
    ///      sees a held frame instead of a stutter.
    ///
    /// Throttled to `Song.video_framerate` (typical 30fps). The main
    /// loop runs at vsync; throttling avoids spamming the worker with
    /// requests that would just overwrite each other.
    /// 本体の重ね表示の合成資源を `ui_prefs.screen_overlay_visible` に合わせて作る / 捨てる。
    /// 作ったときは画像をディスクから読み直す (CPU 側の staging は upload 済みで捨ててある。
    /// preview を後から開いたときと同じ経路で、冪等)。
    fn sync_screen_overlay(state: &mut RunnerState) {
        match (state.app.ui_prefs.screen_overlay_visible, state.screen_compositor.is_some()) {
            (true, false) => {
                state.screen_compositor = Some(crate::video_compositor::VideoCompositor::new());
                state.app.begin_asset_decode("重ね表示用の画像を読込中");
            }
            (false, true) => {
                if let Some(mut compositor) = state.screen_compositor.take() {
                    compositor.clear_all(&mut state.renderer);
                }
            }
            _ => {}
        }
    }

    /// `AppData.pending_image_uploads` を drain し、staging された BGRA を
    /// **main / preview の両 renderer へそれぞれアップロード**する。
    ///
    /// # なぜ両方に上げるのか (r.md #42 レビュー指摘)
    ///
    /// `TextureHandle` は `NonZeroU32` だけを持ち、どの renderer のものかを持たない。
    /// `TextureStore` は renderer-local で id を 1 から採番するので、**preview が払い出した
    /// handle を main の scene に流すと別テクスチャに別名衝突する** (動画クリップの
    /// サムネイル位置に別の絵が出る、あるいは無言で描画 skip)。これは本 commit が
    /// [`TextureStore::new_starting_at`] の doc で「世代間で id を巻き戻すな」として
    /// 定義した欠陥クラスの **renderer 間版**。
    ///
    /// よって arrangement のサムネイル用 (main) と preview 合成用 (preview) は
    /// **それぞれの renderer で作った別々の handle** を持つ。`image_texture_cache` は
    /// main 専用 (arrangement が読む)、preview は自前の `image_textures` を持つ。
    ///
    /// CPU staging (`image_source_bgra`) はアップロード後に捨てる (メモリ SSoT はディスク)。
    /// preview を後から開いた場合は `sync_preview_window` が再 decode を起動する。
    fn drain_image_uploads(state: &mut RunnerState) {
        if state.app.cur.media.pending_image_uploads.is_empty() {
            return;
        }
        let pending: Vec<_> = std::mem::take(&mut state.app.cur.media.pending_image_uploads);
        for image_source_id in pending {
            let Some(pixels) =
                state.app.cur.media.image_source_bgra.remove(&image_source_id)
            else {
                continue; // already uploaded (= rapid undo path)
            };
            // main (arrangement のサムネイル) はアニメーションでも先頭フレームだけ。
            let (w, h) = (pixels.width, pixels.height);
            let Some(bgra) = pixels.frames.first() else {
                continue;
            };
            // main: arrangement クリップのサムネイル用。既に同 id の texture を持って
            // いれば作り直さない (preview を開いたときの再 staging で無駄に確保しない)。
            // 寸法が変わる再 import 等では旧 handle を destroy してから差し替える
            // (上書きするだけだと GPU 側 store に orphan が積み上がる)。
            let existing = state
                .app
                .cur.peph
                .image_texture_cache
                .get(&image_source_id)
                .copied()
                .filter(|handle| state.renderer.texture_size(*handle) == Some((w, h)));
            let main_handle = match existing {
                Some(handle) => handle,
                None => {
                    if let Some(old) =
                        state.app.cur.peph.image_texture_cache.remove(&image_source_id)
                    {
                        state.renderer.destroy_texture(old);
                    }
                    let handle = state.renderer.create_texture_bgra(w, h);
                    state
                        .app
                        .cur.peph
                        .image_texture_cache
                        .insert(image_source_id, handle);
                    handle
                }
            };
            state.renderer.upload_texture_bgra(main_handle, bgra);
            // preview: 合成用 (開いていれば)。preview 側は自前 map が SSoT。全フレームを上げる。
            if let Some(preview) = state.preview.as_mut() {
                preview.compositor.upload_image_bgra(&mut preview.renderer, image_source_id, &pixels);
            }
            // 本体の重ね表示 (`docs/plan_daw_screen_mv.md` P1)。サムネイル用の `image_texture_cache` とは
            // 別に、アニメーションの全フレームを持つ。
            if let Some(screen) = state.screen_compositor.as_mut() {
                screen.upload_image_bgra(&mut state.renderer, image_source_id, &pixels);
            }
        }
    }

    fn drive_video_plan(state: &mut RunnerState) {
        // Step 1: always drain results first, even on throttled
        // frames. Decoded frames are precious — uploading them is
        // cheap (GPU memcpy) and keeps the texture fresh.
        Self::drain_preview_worker_results(state);

        // Throttle the request side. Use a small floor (24fps =
        // ~41ms) so a malformed project framerate (0 / NaN) still
        // permits some decoding.
        let frame_interval_ms = {
            let fps = state.app.cur.song_doc.song().video_framerate.max(1.0);
            (1000.0 / fps).round().max(33.0) as u64
        };
        let now = Instant::now();
        if let Some(last) = state.last_preview_drive_at
            && now.duration_since(last).as_millis() < frame_interval_ms as u128
        {
            return;
        }
        state.last_preview_drive_at = Some(now);

        let Some(playhead_beat) = state.app.cur.transport.playhead_beat else {
            state.video_plan = crate::video_compositor::FramePlan::default();
            return;
        };
        // 何を映すかは 1 回だけ組み、preview と本体の重ね表示が同じものを描く
        // (`docs/plan_daw_screen_mv.md` P1)。
        state.video_plan = crate::video_compositor::build_frame_plan(
            &state.app,
            &state.cached_rings,
            &state.playback_worker,
            playhead_beat,
        );
    }

    /// docs/plan_video_perf.md P4: drain the worker's ring snapshots
    /// and upload each ring slot into the preview window's
    /// per-`(source_id, slot_idx)` texture cache, then record the
    /// ring slot metadata in `state.cached_rings` so the composite
    /// pass can pick the slot nearest to the current playhead.
    /// Idempotent / cheap when the worker is idle.
    fn drain_preview_worker_results(state: &mut RunnerState) {
        let rings = state.playback_worker.drain_results();
        if rings.is_empty() {
            return;
        }
        for ring in rings {
            let source_id = ring.source_id;
            let mut cached: Vec<CachedRingSlot> = Vec::with_capacity(ring.slots.len());
            for slot in &ring.slots {
                let t_upload_start = std::time::Instant::now();
                // libav is a 1-frame-latest BGRA sink, so the worker only fills
                // slot 0 (docs/plan_video_decode_unify.md).
                let (frame_bytes, w, h, slot_idx) = (
                    slot.frame.bgra.len(),
                    slot.frame.width,
                    slot.frame.height,
                    0_u8,
                );
                // texture は窓 (Device) ごと。開いている側すべてへ同じ key で上げる。
                if let Some(preview) = state.preview.as_mut() {
                    preview.compositor.upload_frame(&mut preview.renderer, source_id, slot_idx, &slot.frame);
                }
                if let Some(screen) = state.screen_compositor.as_mut() {
                    screen.upload_frame(&mut state.renderer, source_id, slot_idx, &slot.frame);
                }
                cached.push(CachedRingSlot {
                    target_micros: slot.target_micros,
                    slot_idx,
                    width: w,
                    height: h,
                });
                if slot.target_micros > 0 && state.preview_upload_log_remaining > 0 {
                    state.preview_upload_log_remaining =
                        state.preview_upload_log_remaining.saturating_sub(1);
                    let upload_ms = t_upload_start.elapsed().as_millis() as u64;
                    tracing::info!(
                        video_source_id = source_id,
                        source_micros = slot.target_micros,
                        variant = "bgra",
                        slot_idx,
                        width = w,
                        height = h,
                        frame_bytes,
                        upload_ms,
                        "preview upload timing"
                    );
                }
            }
            // Keep cached slots ordered by `target_micros` so the
            // nearest-slot binary search in `nearest_ring_slot` works.
            cached.sort_by_key(|s| s.target_micros);
            state.cached_rings.insert(source_id, cached);
        }
    }

    /// docs/plan_video.md P3.5: drain `AppData.pending_thumbnail_uploads`
    /// by creating GPU textures via the live `Renderer`. Each successful
    /// upload populates `video_texture_cache` for arrangement_view to
    /// read in the same frame (P3.6). The staged RGBA bytes are dropped
    /// from `video_thumbnail_rgba` once on GPU — no need to keep the
    /// CPU-side copy.
    fn drain_video_thumbnail_uploads(
        app: &mut AppData,
        renderer: &mut Renderer<WinitWindow>,
    ) {
        if app.cur.media.pending_thumbnail_uploads.is_empty() {
            return;
        }
        let pending: Vec<_> = std::mem::take(&mut app.cur.media.pending_thumbnail_uploads);
        for video_source_id in pending {
            // It's possible the source was unloaded between the
            // import and the next frame (= rapid undo path). Just
            // skip — the GPU is the source of truth and a missing
            // RGBA staging means there's nothing to upload.
            let Some((w, h, rgba)) = app.cur.media.video_thumbnail_rgba.remove(&video_source_id)
            else {
                continue;
            };
            // 同 id の旧 texture は必ず destroy してから差し替える。 サムネイルは
            // **ネイティブ解像度** (`extract_thumbnail` は downscale しない) なので
            // 4K なら 1 枚 33MB。 上書きするだけだと再 import / project 開き直しの
            // たびに GPU 側 store に orphan が積み上がる。
            if let Some(old) = app.cur.peph.video_texture_cache.remove(&video_source_id) {
                renderer.destroy_texture(old);
            }
            let handle = renderer.create_texture(w, h);
            renderer.upload_texture_rgba(handle, rgba.as_slice());
            // 同 id への再 upload では旧 handle を必ず解放する (insert で
            // 上書きすると GPU テクスチャがそのまま漏れる)。
            if let Some(old) = app
                .cur.peph
                .video_texture_cache
                .insert(video_source_id, handle)
            {
                renderer.destroy_texture(old);
            }
        }
    }

    /// r.md #59: GPU メモリ使用量を 60 秒ごとに 1 行ログする。
    ///
    /// 「気付いたら GPU メモリを大量に使っていた」 類の報告は、 後から原因を切り分けようにも
    /// 当時の数値が残っていないと何も言えない。 wgpu の allocator report (`total_allocated_bytes`
    /// = 実確保、 `total_reserved_bytes` = block 予約込み) をログに残しておけば、
    /// `%LOCALAPPDATA%\daw_01\logs` を後追いするだけで「増え続けているのか」 が判る。
    ///
    /// 60 秒間隔なのでコスト無視できる (report 生成は allocator の block 走査のみ)。
    fn log_gpu_memory_periodically(state: &mut RunnerState, now: Instant) {
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
        if state.last_gpu_memory_log.is_some_and(|t| now.duration_since(t) < INTERVAL) {
            return;
        }
        state.last_gpu_memory_log = Some(now);
        // **main と preview は別々の wgpu Device**。 main だけ見ると preview 側 (動画フレーム /
        // 映像効果の中間 target / composite pool) が丸ごと死角に入る。 r.md #59 の調査では
        // main が 148 MiB で横ばいなのにプロセス全体は 1 GiB という乖離が実際に出た。
        Self::log_one_device_memory(state.renderer.device(), "main");
        if let Some(preview) = state.preview.as_ref() {
            Self::log_one_device_memory(preview.renderer.device(), "preview");
        }
    }

    /// 1 つの `wgpu::Device` の allocator report を 1 行ログする ([`Self::log_gpu_memory_periodically`] の下請け)。
    ///
    /// report は DX12 / Vulkan バックエンドのみ実装 (wgpu-hal 29)。 非対応なら何も出さない。
    fn log_one_device_memory(device: Option<&wgpu::Device>, which: &'static str) {
        let Some(report) = device.and_then(wgpu::Device::generate_allocator_report) else {
            return;
        };
        // ラベル別の内訳 (上位 6 件)。 totals だけだと「どの資産が増えたか」 が判らず、
        // 増加を見つけても切り分けに実機の再現待ちが発生する。 wgpu のラベルは
        // `"glyphon atlas"` / `"texture pool entry (render target)"` のように資産名そのもの。
        let mut by_label: std::collections::BTreeMap<&str, (usize, u64)> =
            std::collections::BTreeMap::new();
        for a in &report.allocations {
            let e = by_label.entry(a.name.as_str()).or_default();
            e.0 += 1;
            e.1 += a.size;
        }
        let mut top: Vec<_> = by_label.into_iter().collect();
        top.sort_unstable_by_key(|(_, (_, bytes))| std::cmp::Reverse(*bytes));
        let breakdown = top
            .iter()
            .take(6)
            .map(|(name, (count, bytes))| format!("{name} x{count}={}MiB", bytes / (1024 * 1024)))
            .collect::<Vec<_>>()
            .join(", ");
        tracing::info!(
            device = which,
            allocated_mib = report.total_allocated_bytes / (1024 * 1024),
            reserved_mib = report.total_reserved_bytes / (1024 * 1024),
            allocations = report.allocations.len(),
            %breakdown,
            "gpu memory"
        );
    }

    /// r.md #42: `AppData` が参照を捨てた **main renderer** の `TextureHandle` を
    /// 実際に解放する。
    ///
    /// `AppData` は `Renderer` を持たない (持たせるとモデルが GPU に依存する) ので、
    /// 破棄は「予約を積む → runner が drain して destroy」 の 2 段で行う。
    /// これが無いと cache の `clear()` は参照を捨てるだけで GPU 側 store に
    /// entry が残り続け、 プロジェクトを開き直すたびに VRAM が単調増加する。
    ///
    /// project 切替 (`reset_song_scoped_state`) と GPU 復旧
    /// (`rebuild_gpu_derived_caches`) の **両方**がこの 1 本の口を使う
    /// (後者は project_id が変わらないので世代印では表現できない)。
    fn drain_texture_destroys(app: &mut AppData, renderer: &mut Renderer<WinitWindow>) {
        for handle in app.ui_ephemeral.pending_texture_destroys.drain(..) {
            renderer.destroy_texture(handle);
        }
    }

    /// プロジェクトが切り替わったら GPU 側の Song スコープ状態を解放する。
    ///
    /// `VideoSourceId` / `ImageSourceId` は Song スコープの名前 (project ごとに
    /// 1 から再採番) なので、テクスチャを id で引き継ぐと **前 project の
    /// サムネイル・画像・動画フレームが新 project のクリップに出る**。
    ///
    /// ここが担当するのは **`TextureHandle` として `AppData` から渡せないもの**
    /// だけ: preview window が自前で所有するフレーム / 画像テクスチャと、それを
    /// 指す decode ring スナップショット。main renderer 上のテクスチャは
    /// `reset_song_scoped_state` が破棄予約へ積み、[`Self::drain_texture_destroys`]
    /// が解放する (破棄の口を 2 つ持たない = 二重解放も取りこぼしも起きない)。
    fn release_project_scoped_gpu_state(state: &mut RunnerState) {
        let generation = state.app.ui_ephemeral.project_generation;
        if generation == state.released_project_generation {
            return;
        }
        state.released_project_generation = generation;
        // preview 側のフレーム / 画像テクスチャ (`(source_id, slot)` keyed) と、
        // それを指す ring スナップショットは対で捨てる。
        if let Some(preview) = state.preview.as_mut() {
            preview.compositor.clear_all(&mut preview.renderer);
        }
        if let Some(screen) = state.screen_compositor.as_mut() {
            screen.clear_all(&mut state.renderer);
        }
        state.video_plan = crate::video_compositor::FramePlan::default();
        state.cached_rings.clear();
    }
}

/// 本体の窓でプロジェクトの縦横比に収めた箱 (重ね表示の描画と同じ計算)。
fn screen_project_box(state: &RunnerState) -> (f32, f32, f32, f32) {
    let size = state.renderer.size();
    let res = state.video_plan.project_resolution;
    crate::video_compositor::aspect_fit_rect((size.width as f32, size.height as f32), (res.0 as f32, res.1 as f32))
}

/// r.md #42: GPU 再初期化が [`GPU_RECOVERY_GIVEUP`] 以上失敗し続けたときに
/// 「保存して再起動してください」 を伝える **OS 描画の**メッセージボックス。
///
/// 自前のモーダルは `Renderer` が死んでいる間は 1 ピクセルも描けないので、 この状況で
/// ユーザーに何かを伝える手段は OS 側が描くダイアログしかない。 8/1 のログではこの
/// 通知が無かったために、 ユーザーは ✕ を 4 回押して諦め強制終了している。
///
/// **別スレッド + owner-modal** で開く (`spawn_file_dialog` と同じ理由: 同期に開くと
/// dialog 自身のメッセージポンプが GUI スレッドで回り、 復旧リトライが止まる)。
/// 作業内容は既存の autosave (90 秒間隔) が守っているので、 勝手な保存や終了はしない。
fn spawn_gpu_giveup_dialog(parent: Option<crate::os_window::OsWindow>) {
    let dialog = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("GPU を再初期化できません")
        .set_description(
            "グラフィックデバイスが応答しないため画面を再描画できません。\n\
             プロジェクトを保存して daw_01 を再起動してください。\n\
             (再初期化は背後で試行を続けます)",
        )
        .set_buttons(rfd::MessageButtons::Ok);
    let dialog = match parent {
        Some(parent) => dialog.set_parent(&parent),
        None => dialog,
    };
    std::thread::spawn(move || {
        dialog.show();
    });
}

// winit → 中立イベントの写像 (map_*) と query_cursor_pos_in_window は
// daw_ui_platform::winit_backend に一本化 (Phase 4 で手写しミラーを撤去)。


#[cfg(test)]
mod tests {
    use super::*;
    use daw_ui_renderer::RenderError;

    fn err() -> RenderError {
        RenderError::Validation("test".into())
    }

    /// r.md #42 レビュー指摘: main の成功で preview の抑制状態が消えると、
    /// preview だけが恒常エラーのときレート制限が完全に無効になる (60 行/秒)。
    ///
    /// `RenderErrorLog` は窓ごとに独立していて、`reset()` は **その窓の** 状態しか
    /// 触らないことを固定する。
    #[test]
    fn render_error_log_is_per_window_and_reset_does_not_leak() {
        let t0 = Instant::now();
        let mut main_log = RenderErrorLog::default();
        let mut preview_log = RenderErrorLog::default();

        // preview の 1 件目は出力される。
        assert!(preview_log.record(t0, "preview render error", &err()));
        // main が成功して reset しても、preview の抑制状態は消えない。
        main_log.reset();
        // 同じ 1 秒窓の中の 2 件目は抑制される (= ここが以前は素通りしていた)。
        let t1 = t0 + std::time::Duration::from_millis(16);
        assert!(!preview_log.record(t1, "preview render error", &err()));
        assert!(!preview_log.record(
            t0 + std::time::Duration::from_millis(999),
            "preview render error",
            &err()
        ));
        // 窓を跨いだら再び出力し、抑制件数が畳まれる。
        let t2 = t0 + RenderErrorLog::INTERVAL;
        assert!(preview_log.record(t2, "preview render error", &err()));
        assert_eq!(preview_log.suppressed, 0);
    }

    /// 自分の窓が成功したときは抑制状態を畳む (= 次のエラーは即座に 1 行出る)。
    #[test]
    fn render_error_log_reset_clears_own_window() {
        let t0 = Instant::now();
        let mut log = RenderErrorLog::default();
        assert!(log.record(t0, "render error", &err()));
        assert!(!log.record(t0 + std::time::Duration::from_millis(1), "render error", &err()));
        log.reset();
        assert!(log.record(t0 + std::time::Duration::from_millis(2), "render error", &err()));
    }

    /// GPU 復旧の backoff は「毎フレーム再試行」 に戻らず、上限で頭打ちになること
    /// (present しないと vsync 律速が消えるので、無制限再試行は 860fps スピンになる)。
    #[test]
    fn gpu_retry_backoff_is_monotonic_and_capped() {
        let mut prev = std::time::Duration::ZERO;
        for attempts in 0..10 {
            let d = gpu_retry_backoff(attempts);
            assert!(d >= std::time::Duration::from_millis(250), "毎フレーム再試行に戻らない");
            assert!(d <= std::time::Duration::from_secs(2), "上限 2 秒");
            if attempts <= 3 {
                assert!(d >= prev, "段階的に伸びる");
            }
            prev = d;
        }
        assert_eq!(gpu_retry_backoff(3), gpu_retry_backoff(100), "上限で頭打ち");
    }
}
