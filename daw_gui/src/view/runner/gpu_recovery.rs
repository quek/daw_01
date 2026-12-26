//! GPU を失った (device lost / メモリ不足) 後の作り直し。

use std::time::Instant;

use daw_ui_platform::WindowBackend as _;
use winit::event_loop::{ActiveEventLoop, ControlFlow};

use super::{Runner, spawn_gpu_giveup_dialog};

/// r.md #42: device lost からの復旧進行状態。
pub(super) struct GpuRecovery {
    /// 消失を検出した時刻 (= [`GPU_RECOVERY_GIVEUP`] 判定の起点)。
    lost_at: Instant,
    /// 次に再試行する時刻。
    pub(super) retry_at: Instant,
    /// 連続失敗回数 (backoff 段数)。
    attempts: u32,
    /// 作り直してもすぐまた失うのを、続けて繰り返した回数 ([`AGAIN_WITHIN`])。
    repeats: u32,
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

/// 作り直してからこの間にまた失ったら、同じ原因 (曲の画像が VRAM に収まらない等) の繰り返しとみなす。
const AGAIN_WITHIN: std::time::Duration = std::time::Duration::from_secs(60);
/// 続けてこの回数だけ繰り返したら、画像を読み直さない。
const IMAGES_GIVEUP: u32 = 3;

/// 済んだ作り直し。
pub(super) struct Recovered {
    at: Instant,
    repeats: u32,
}

impl Runner {
    /// r.md #42: device lost を検出した。 復旧シーケンスを開始する (既に進行中なら no-op)。
    pub(super) fn begin_gpu_recovery(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(state) = self.state.as_mut() else { return };
        if state.gpu_recovery.is_some() {
            return;
        }
        let now = Instant::now();
        tracing::warn!("gpu device lost — 復旧を開始します");
        if let Some(ex) = state.screen_export.take() {
            ex.abort_gpu_lost(&mut state.app, &mut state.renderer);
        }
        state.app.ui_ephemeral.status_message = "GPU を再初期化しています…".into();
        let again = state.gpu_recovered.take().filter(|r| now.duration_since(r.at) < AGAIN_WITHIN);
        let repeats = again.map_or(0, |r| r.repeats + 1);
        // 繰り返しているなら間を空ける (作り直しと画像の読み直しで回り続けない)。
        let retry_at = if repeats == 0 { now } else { now + gpu_retry_backoff(repeats) };
        state.gpu_recovery = Some(GpuRecovery {
            lost_at: now,
            retry_at,
            attempts: 0,
            repeats,
            giveup_notified: false,
        });
        if repeats == 0 {
            self.attempt_gpu_recovery(event_loop);
        } else {
            event_loop.set_control_flow(ControlFlow::WaitUntil(retry_at));
        }
    }

    /// GPU 資産を作り直す 1 回の試行。 成功したら復旧状態を畳んで再描画を要求し、
    /// 失敗したら backoff して `ControlFlow::WaitUntil` で次を予約する。
    pub(super) fn attempt_gpu_recovery(&mut self, event_loop: &dyn ActiveEventLoop) {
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
            if r.is_ok() {
                state.screen_fx = super::screen_fx::ScreenFx::default();
                if let Some(screen) = state.screen_compositor.as_mut() {
                    screen.forget_gpu();
                }
            }
            if let (Ok(()), Some(device), Some(queue)) = (&r, state.renderer.device(), state.renderer.queue()) {
                crate::editor_link::set_gpu(device, queue);
            }
            r
        };

        if let (Ok(()), Ok(())) = (&preview_result, &main_result) {
            // 粗粒度描画キャッシュに旧世代の TextureHandle が焼き込まれているので必ず捨てる。
            // これを忘れると build も test も clippy も通るのに絵だけ欠ける。
            state.ui.invalidate_scene_cache();
            // GPU 上にしか無かった派生データ (動画サムネイル / 画像) をディスクから再構築。
            let repeats = recovery.repeats;
            let images = repeats < IMAGES_GIVEUP;
            state.app.rebuild_gpu_derived_caches(images);
            state.app.ui_ephemeral.status_message = if images {
                "GPU を再初期化しました".into()
            } else {
                "GPU のメモリが足りないので、画像を読み直さずに続けます".into()
            };
            state.gpu_recovered = Some(Recovered { at: Instant::now(), repeats });
            state.gpu_recovery = None;
            state.render_error_log.reset();
            state.preview_error_log.reset();
            state.window.request_redraw();
            if let Some(p) = state.preview.as_ref() {
                p.window.request_redraw();
            }
            event_loop.set_control_flow(ControlFlow::Wait);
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
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            now + backoff,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
