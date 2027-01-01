//! Offline WAV render. Drives the same worker rig and per-plugin
//! `ProcessData` shmem the live audio thread uses, but freewheels through
//! the song as fast as the plugin chain allows. The CPAL callback
//! cooperates by checking `EngineShared::export_running` and writing
//! silence while we hold the resources (see [`crate::engine::LocalState::process_buffer`]).
//!
//! Threading model: the daw_audio receive loop reserves
//! `EngineShared::export_running` (compare_exchange, to mute the CPAL
//! callback and serialize against a second export), resets `export_cancel`,
//! then spawns `run_export` on a dedicated `std::thread`. The export thread:
//!
//! 0. Waits for the live callback to leave its in-flight buffer
//!    (`EngineShared::live_rendering`); every later buffer sees the reservation.
//! 1. Allocates its own `scratch` / `master_l` / `master_r` (heap is fine
//!    here; this thread is RT-irrelevant once the realtime callback is
//!    parked).
//! 2. Walks the requested window (full export: frame 0 to the song end,
//!    `common::timing::song_end_beat`), calling the live/export 共通の [`render_master_buffer`] every buffer
//!    and writing the master bus into `hound::WavWriter`. master fx chain と
//!    master gain もその中で適用される (§5 — 旧実装は export だけ両方を
//!    素通りしていて、master に挿した limiter / master volume が WAV に
//!    乗らなかった)。
//!
//! The spawn closure (not `run_export`) releases `export_running` after this
//! returns, on every path, so live playback can resume.
//!
//! `clap_plugin_render.set(CLAP_RENDER_OFFLINE)` is bookended by the GUI
//! around this call (it sends `PluginCommand::SetRenderMode(Offline)` to
//! the plugin host before triggering the export, and `Realtime` after).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result};
use common::loudness_report::{LoudnessCollector, LoudnessReport};
use common::model::Song;
use common::protocol::{RenderScope, WavExportKind};
use hound::{SampleFormat, WavSpec, WavWriter};

use crate::audio_clip_renderer::AudioClipRenderer;
use crate::audio_worker::PoolRun;
use crate::engine::{EngineShared, PluginRefs, ProjectShared, WorkerRig};
use crate::export_live::{LiveBlock, LiveRecorder};
use crate::export_tail::{TAIL_MAX_SECONDS, TailWriter};
use crate::export_taps::ExportTaps;
use crate::graph::{Schedule, compile_schedule, render_master_buffer};
use crate::mixer::TrackScratch;

/// Outcome of [`run_export`]. `cancelled` distinguishes a user abort
/// (`AudioCommand::CancelExport`) from success / error so the host can
/// branch on a typed flag instead of matching an error string.
pub struct ExportOutcome {
    /// Frames written to the WAV (0 when cancelled — the partial file is
    /// deleted).
    pub frames: u64,
    /// `true` if the render was aborted via `EngineShared::export_cancel`.
    pub cancelled: bool,
}

/// How the offline render walks the song relative to the window it writes.
/// The render always *writes* only `[write_start, write_end)` (plus tail),
/// but where it starts *walking* differs by intent.
///
/// 範囲は **拍** で受ける (r.md #54)。拍→サンプル換算は
/// [`common::automation::beats_to_samples`] = tempo automation を積分する
/// SSoT 一本に統一してあり、GUI 側は換算しない。定数 BPM で換算したフレームを
/// 送っていた旧形は、テンポカーブのある曲で「指定した小節と実際に走査する位置が
/// ずれる」ので撤去した。
#[derive(Debug, Clone, Copy)]
pub enum RenderSpan {
    /// Full-song export: write (and walk) `0..song_length`. (`ExportWav`
    /// with `range = None`.)
    Full,
    /// User export range: write `[start, end)` and walk **from
    /// `start`** (cold). Audio whose note began before `start` (e.g. a
    /// VOICEVOX phrase, a held note) is therefore *not* retriggered — the
    /// result matches pressing Play at `start`. Plugin tails start dry.
    RangeCold { start_beat: f64, end_beat: f64 },
    /// Clip-FX bounce: write `[start, end)` but walk **from frame 0** (warm)
    /// so plugin state at `start` is fully accumulated (reverb tails /
    /// parameter ramps / sidechain history). (`BounceClipFxOnline`.)
    RangeWarm { start_beat: f64, end_beat: f64 },
}

/// レンダされた 1 ブロックの受け取り先。
///
/// 不変条件 6 (live と export は同じ render 関数) の延長で、**offline 走査も
/// 1 つ** にするための唯一の分岐点。`render_master_buffer` → 窓の切り出し →
/// PDC シフト → tail 判定 → cancel を二重実装せず、「描いた音をどうするか」
/// だけを差し替える。
///
/// 渡るのは書き出し窓 `[write_start, ..)` に入ったフレームだけ。
pub trait RenderSink {
    fn accept(&mut self, l: &[f32], r: &[f32]) -> Result<()>;
}

/// WAV ファイルへ書く sink (従来の書き出し)。
struct WavSink<'a> {
    writer: &'a mut WavWriter<std::io::BufWriter<std::fs::File>>,
}

impl RenderSink for WavSink<'_> {
    fn accept(&mut self, l: &[f32], r: &[f32]) -> Result<()> {
        for (a, b) in l.iter().zip(r.iter()) {
            self.writer
                .write_sample(*a)
                .context("failed to write WAV sample (left)")?;
            self.writer
                .write_sample(*b)
                .context("failed to write WAV sample (right)")?;
        }
        Ok(())
    }
}

/// ラウドネスを積む sink (r.md #54)。進捗の送出もここが持つ — 収集器が
/// 「どこまで測ったか」と「今の値」の両方を知っている唯一の場所なので、
/// 走査ループ側の `on_progress` (フレーム数だけ) とは分けている。
struct LoudnessSink<F: FnMut(LoudnessReport)> {
    collector: LoudnessCollector,
    on_progress: F,
    last_at: std::time::Instant,
}

impl<F: FnMut(LoudnessReport)> RenderSink for LoudnessSink<F> {
    fn accept(&mut self, l: &[f32], r: &[f32]) -> Result<()> {
        self.collector.push(l, r);
        // 走査は実時間より遥かに速いので、進捗は wall-clock で間引く
        // (ExportWavProgress と同じ 250ms)。
        if self.last_at.elapsed() >= std::time::Duration::from_millis(250) {
            self.last_at = std::time::Instant::now();
            (self.on_progress)(self.collector.report(false));
        }
        Ok(())
    }
}

/// [`run_loudness_analysis`] の結果。
pub struct LoudnessOutcome {
    pub report: LoudnessReport,
    pub cancelled: bool,
}

/// Run the offline WAV export to completion. Blocks the caller until the
/// file is finalised. RT-irrelevant — the CPAL callback writes silence
/// while `engine_shared.export_running` is set.
///
/// `span` selects the written window and where the walk starts (see
/// [`RenderSpan`]): `Full` (whole song), `RangeCold` (user export range —
/// walk from the range start), or `RangeWarm` (clip bounce — walk from 0 to
/// warm plugin state). `write_video_sidecars` persists the sidecars the offline
/// video render needs next to the WAV — `.modenv` (modulation envelopes) と
/// `.launcher` (r.md #87: ランチャーの走行状態の遷移列)。動画書き出しだけが
/// 読むので、単体の WAV 書き出し / クリップ bounce は `false` を渡す。
///
/// Returns the number of frames written to the WAV (the requested range plus
/// however long the tail rang, `crate::export_tail`).
///
/// `on_progress(done, total, written)` is called every render buffer with the
/// song-body samples rendered so far (`done`, capped at the body length),
/// the body length in samples (`total`) and the frames written to the WAV
/// (`written`). It may block to pace the render (off-RT). The caller is expected to
/// throttle the actual IPC send. Standalone WAV export passes a sender
/// that emits `AudioEvent::ExportWavProgress`; the clip-range bounce
/// passes a no-op (no progress overlay).
///
/// Cancellation: if `EngineShared::export_cancel` is raised mid-render
/// (via `AudioCommand::CancelExport`), the loop breaks, the partial WAV is
/// deleted, and the function returns `Ok(ExportOutcome { cancelled: true, .. })`
/// (a cancel is not an error).
///
/// `scope` = どの処理段を通すか (WAV 書き出しは `RenderScope::Mix`、クリップ bounce は
/// `PostFx` / `Sources`)。走査 / 描く関数は scope に依らず同じで、compile する program の形だけが変わる。
#[allow(clippy::too_many_arguments)]
pub fn run_export(
    path: PathBuf,
    engine_shared: Arc<EngineShared>,
    project: Arc<ProjectShared>,
    song: Song,
    sample_rate: u32,
    max_frames: usize,
    span: RenderSpan,
    scope: RenderScope,
    kind: WavExportKind,
    on_progress: impl FnMut(u64, u64, u64),
) -> Result<ExportOutcome> {
    export_wav(
        path,
        engine_shared,
        project,
        song,
        sample_rate,
        max_frames,
        span,
        scope,
        kind,
        WINDOW_CLOSE_TIMEOUT,
        on_progress,
    )
}

/// [`run_export`] の本体。`window_close_timeout` = stall の窓が閉じるのを待つ上限 (本番は [`WINDOW_CLOSE_TIMEOUT`]。
/// 検査は、閉じないまま諦める枝を短く通すために縮める)。
#[allow(clippy::too_many_arguments)]
pub(crate) fn export_wav(
    path: PathBuf,
    engine_shared: Arc<EngineShared>,
    project: Arc<ProjectShared>,
    song: Song,
    sample_rate: u32,
    max_frames: usize,
    span: RenderSpan,
    scope: RenderScope,
    kind: WavExportKind,
    window_close_timeout: std::time::Duration,
    on_progress: impl FnMut(u64, u64, u64),
) -> Result<ExportOutcome> {
    let write_video_sidecars = kind.writes_sidecars();
    let song = Arc::new(song);
    let win = RenderWindow::resolve(&song, sample_rate, span, kind.renders_tail())?;
    let (write_start, write_end, walk_start, total_samples) =
        (win.write_start, win.write_end, win.walk_start, win.total_samples);
    // docs/plan_modulation.md §7: derive the modulation sidecar path up front,
    // before `path` is moved into the WAV writer below.
    let sidecar_path = common::mod_sidecar::ModEnvSidecar::sidecar_path(&path);
    let launcher_sidecar_path = common::launcher_sidecar::LauncherSidecar::sidecar_path(&path);
    let live_path = common::live_sidecar::sidecar_path(&path);
    let video = write_video_sidecars.then_some(VideoRecords {
        live: match &kind {
            WavExportKind::Video { screen: Some(devices), .. } => Some((live_path.as_path(), devices)),
            _ => None,
        },
    });
    let n_tracks = song.tracks.len();
    let song_length_samples = win.song_length_samples;

    tracing::info!(
        path = %path.display(),
        sample_rate,
        n_tracks,
        song_length_samples,
        write_start,
        write_end,
        walk_start,
        write_video_sidecars,
        "starting offline WAV export"
    );

    let spec = WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 32,
        sample_format: SampleFormat::Float,
    };
    wait_for_live_exit(&engine_shared)?;
    let mut writer = WavWriter::create(&path, spec)
        .with_context(|| format!("failed to create WAV {}", path.display()))?;

    // Plugins are reinitialised (deactivate→activate) by the GUI's
    // `begin_wav_export` → `ReinitAllPlugins` handshake *before* this
    // render runs, so a cold range / full export starts from a clean state (no
    // live reverb tail / VOICEVOX phrase / synth voice bleeding into the head).
    let render_result = {
        let mut sink = WavSink { writer: &mut writer };
        render_loop(
            &engine_shared,
            &project,
            &song,
            scope,
            sample_rate,
            max_frames,
            total_samples,
            write_start,
            write_end,
            walk_start,
            win.end_beat,
            video,
            window_close_timeout,
            &mut sink,
            on_progress,
        )
    };

    let RenderOutcome { frames_written, env_sidecar, launcher_sidecar, vis_sidecar, cancelled } = match render_result {
        Ok(outcome) => outcome,
        Err(e) => {
            // 途中で切れた WAV を、出来上がりと見間違える形で残さない。
            drop(writer);
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
    };

    // User aborted mid-render: discard the partial WAV (don't finalize —
    // an un-finalized hound header would leave a corrupt file) and report
    // the cancel via the typed `cancelled` flag (not an error). The
    // modulation sidecar was never written on this path.
    if cancelled {
        drop(writer);
        let _ = std::fs::remove_file(&path);
        tracing::info!(path = %path.display(), frames_written, "offline WAV export cancelled");
        return Ok(ExportOutcome { frames: 0, cancelled: true });
    }

    // docs/plan_modulation.md §7: persist the modulation envelope sidecar next
    // to the WAV (skip when there were no sources). Best-effort — a sidecar
    // write failure must not fail the audio export; the video render falls back
    // to no modulation (curve/base only).
    if !env_sidecar.is_empty()
        && let Err(e) = env_sidecar.write(&sidecar_path)
    {
        tracing::warn!(
            error = %e,
            path = %sidecar_path.display(),
            "failed to write modulation env sidecar"
        );
    }

    // r.md #87 §3.6: ランチャーの走行状態も同じ best-effort で隣へ置く。
    // 読めなければ動画側は `Song.launcher` (= 撃った起点) へ倒れるので、
    // 書けなかったことで書き出し自体を失敗させない。
    if !launcher_sidecar.is_empty()
        && let Err(e) = launcher_sidecar.write(&launcher_sidecar_path)
    {
        tracing::warn!(
            error = %e,
            path = %launcher_sidecar_path.display(),
            "failed to write launcher sidecar"
        );
    }

    // `docs/plan_daw_screen_mv.md` P4: 可視化の音も同じ best-effort (読めなければ動画側は無音の絵)。
    if let Some(vis) = vis_sidecar {
        let vis_path = common::vis_sidecar::VisSidecar::sidecar_path(&path);
        if let Err(e) = vis.write(&vis_path) {
            tracing::warn!(error = %e, path = %vis_path.display(), "failed to write visualizer sidecar");
        }
    }

    writer
        .finalize()
        .with_context(|| format!("failed to finalize WAV {}", path.display()))?;

    tracing::info!(
        path = %path.display(),
        frames_written,
        "offline WAV export finished"
    );
    Ok(ExportOutcome { frames: frames_written, cancelled: false })
}

/// 走査する窓 (サンプル)。`RenderSpan` (拍) を engine 側 SSoT で解決した結果。
struct RenderWindow {
    /// 曲本体の長さ [samples] (tempo automation を積分した値)。
    song_length_samples: u64,
    /// sink へ渡し始める / 終える位置。
    write_start: u64,
    write_end: u64,
    /// 走査を開始する位置 (cold = write_start、warm/full = 0)。
    walk_start: u64,
    /// `write_end` の拍。
    end_beat: f64,
    /// 走査の終端 (= write_end + tail、tail 無しなら write_end)。
    total_samples: u64,
}

impl RenderWindow {
    /// 拍 → サンプル換算はここ 1 箇所 (`beats_to_samples` = tempo automation を
    /// 積分する SSoT)。`tail` が false のときは減衰を測らず窓ちょうどで止める
    /// (ラウドネス解析 = 「範囲のラウドネス」であって範囲外の残響ではない)。
    fn resolve(song: &Song, sample_rate: u32, span: RenderSpan, tail: bool) -> Result<Self> {
        if song.bpm <= 0.0 {
            anyhow::bail!("song.bpm must be positive (got {})", song.bpm);
        }
        // A2 (r.md #8): tempo automation を持つ曲も再生と同じ尺で焼くため、 song body の
        // sample 長は SongTempo カーブを積分して求める (constant-bpm なら線形
        // `曲末の拍 * 60*SR/bpm` と一致)。
        let song_length_samples = common::automation::beats_to_samples(
            song,
            sample_rate,
            common::timing::song_end_beat(song),
        );
        let to_frames = |beat: f64| {
            common::automation::beats_to_samples(song, sample_rate, beat.max(0.0))
        };
        let end_beat = match span {
            RenderSpan::Full => common::timing::song_end_beat(song),
            RenderSpan::RangeCold { end_beat, .. } | RenderSpan::RangeWarm { end_beat, .. } => end_beat,
        };
        // `write_*` = the window handed to the sink; `walk_start` = where the
        // render starts processing. Cold range starts the walk at `write_start`
        // (no pre-range retrigger); warm range / full start at 0.
        let (write_start, write_end, walk_start) = match span {
            RenderSpan::Full => (0, song_length_samples, 0),
            RenderSpan::RangeCold { start_beat, end_beat } => {
                let s = to_frames(start_beat);
                (s, to_frames(end_beat), s)
            }
            RenderSpan::RangeWarm { start_beat, end_beat } => {
                (to_frames(start_beat), to_frames(end_beat), 0)
            }
        };
        if write_end < write_start {
            anyhow::bail!(
                "invalid render range: end ({write_end}) < start ({write_start}) [samples]"
            );
        }
        // walk past write_end so plugin release tails / verbs can decay
        // (止める所は `crate::export_tail` が決める)。
        let total_samples = if tail {
            write_end.saturating_add(u64::from(sample_rate) * TAIL_MAX_SECONDS)
        } else {
            write_end
        };
        Ok(Self { song_length_samples, write_start, write_end, walk_start, end_beat, total_samples })
    }
}

/// live の buffer が抜けきるのを待つ上限。live の 1 buffer の中で timeout まで待つ dispatch は pair ごとに高々
/// 1 回 (timeout した pair は poison されて以後叩かない) で、pool の stall の判定は進み (手と dispatch) が
/// `DISPATCH_TIMEOUT_MS * 2` 止まったとき。その合計を越えて抜けない callback は詰まったものとして書き出しを
/// 失敗させる (期限内に返る遅い plugin が 1 buffer に積み重なる分は数えていない — それだけ遅い live は鳴っていない)。
const LIVE_EXIT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(
    common::plugin_ref::DISPATCH_TIMEOUT_MS as u64 * (common::worker_bridge::MAX_WORKERS as u64 + 2),
);

/// 予約 (`export_running`、recv loop が立て済み) の後、live の callback が今の buffer を抜けるのを待つ
/// (`EngineShared::live_rendering` の Dekker handshake)。下りているのを見た後に始まる buffer は予約を見て
/// 無音で抜けるので、ここから先の描画は共有の plugin-host worker slot / plugin instance を独占する。
/// 抜けなければ描画しない (live と並んで同じ plugin を叩くくらいなら書き出しを失敗させる)。
pub(crate) fn wait_for_live_exit(engine_shared: &EngineShared) -> Result<()> {
    let deadline = std::time::Instant::now() + LIVE_EXIT_TIMEOUT;
    // 回を抜けた後も、流した先のブロックの手は走っている。予約を見た callback は新しく流さないので、残りが終わるのを待つ。
    let in_flight = || {
        let rig = engine_shared.worker.load_full(); // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        rig.as_deref().and_then(|r| r.pool.as_ref()).is_some_and(|p| p.live_open())
    };
    while engine_shared.live_rendering.load(Ordering::SeqCst) || in_flight() {
        if std::time::Instant::now() >= deadline {
            anyhow::bail!(
                "live audio callback did not finish its buffer within {LIVE_EXIT_TIMEOUT:?}"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    Ok(())
}

/// stall の窓 (`render_master_buffer` が `PoolRun::InFlight`) が閉じるのを待つ上限。窓が続くのは止められた runner が
/// 動き出すまでで、動き出した runner は進行中の dispatch 1 回 (期限つき) を終えると残りの plugin を叩かない
/// (`crate::audio_worker` の module doc)。止められた thread がいつ動き出すかには上限が無いので、これは待つ方針の値 — live の buffer が
/// 抜けるのを待つ上限と揃える。
const WINDOW_CLOSE_TIMEOUT: std::time::Duration = LIVE_EXIT_TIMEOUT;

/// `rig` の pool の stall の窓が閉じるのを `timeout` まで待つ (書き出しのスレッドは off-RT なので寝てよい)。閉じたかは
/// 走査の持ち主 (`WalkOwner`) が drop のときに見る。
fn wait_window_closed(rig: &WorkerRig, timeout: std::time::Duration) {
    let Some(pool) = rig.pool.as_ref() else { return };
    let deadline = std::time::Instant::now() + timeout;
    while pool.lane_open(crate::audio_worker::EXPORT_LANE) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// r.md #54: 範囲のラウドネスをオフラインで解析する。
///
/// [`run_export`] と**同じ走査** (`render_loop` → `render_master_buffer`) を通り、
/// 出力先だけ WAV 書き込みから [`LoudnessCollector`] へ差し替える。したがって
/// 「解析した値」と「同じ範囲を書き出した WAV の値」は構造的に一致する。
///
/// 減衰 tail は測らない (`RenderWindow::resolve(.., tail = false)`) ので、
/// 走査は範囲末尾ちょうどで止まる。中断は `EngineShared::export_cancel`
/// (= `AudioCommand::CancelExport`) で、書き出しと共通。
pub fn run_loudness_analysis(
    engine_shared: Arc<EngineShared>,
    project: Arc<ProjectShared>,
    song: Song,
    sample_rate: u32,
    max_frames: usize,
    span: RenderSpan,
    on_progress: impl FnMut(LoudnessReport),
) -> Result<LoudnessOutcome> {
    let song = Arc::new(song);
    let win = RenderWindow::resolve(&song, sample_rate, span, false)?;
    let (range_start_beat, range_end_beat) = match span {
        RenderSpan::Full => (0.0, common::timing::song_end_beat(&song)),
        RenderSpan::RangeCold { start_beat, end_beat }
        | RenderSpan::RangeWarm { start_beat, end_beat } => (start_beat, end_beat),
    };
    tracing::info!(
        sample_rate,
        write_start = win.write_start,
        write_end = win.write_end,
        range_start_beat,
        range_end_beat,
        "starting offline loudness analysis"
    );

    wait_for_live_exit(&engine_shared)?;

    let mut sink = LoudnessSink {
        collector: LoudnessCollector::new(
            sample_rate,
            range_start_beat,
            range_end_beat,
            win.write_start,
            win.write_end.saturating_sub(win.write_start),
            max_frames,
        ),
        on_progress,
        last_at: std::time::Instant::now(),
    };
    let RenderOutcome { cancelled, .. } = render_loop(
        &engine_shared,
        &project,
        &song,
        // 解析するのは書き出す音と同じ「曲そのまま」。
        RenderScope::Mix,
        sample_rate,
        max_frames,
        win.total_samples,
        win.write_start,
        win.write_end,
        win.walk_start,
        win.end_beat,
        None,
        WINDOW_CLOSE_TIMEOUT,
        &mut sink,
        |_, _, _| {},
    )?;
    let report = sink.collector.report(!cancelled);
    tracing::info!(
        integrated = report.integrated_lufs,
        lra = report.lra_lu,
        true_peak = report.true_peak_dbtp,
        measured_secs = report.measured_secs,
        cancelled,
        "offline loudness analysis finished"
    );
    Ok(LoudnessOutcome { report, cancelled })
}

/// r.md #39: 書き出し窓と走査終端を master 出力の PDC 遅延ぶん **後ろ** へずらす。
///
/// PDC は export でも有効なので (`compile_schedule` は live と共通)、`master_buffer[P]`
/// に載っているのは曲位置 `P - master_latency` の音。素通しで書くと wav 全体が
/// `master_latency` ぶん後ろへずれ、書き出した stem を同じ project の元位置へ貼り戻すと
/// 二重にずれて聞こえる (`daw_gui/tests/real/pdc_real_vst3.rs` が実 VST3 でこの症状を記述)。
///
/// 3 つ全部をずらすのが要点:
/// - `write_start`: 書き始めを遅らせる = 先頭の遅延ぶんを捨てる → `wav[0]` が曲位置 `write_start`
/// - `write_end`: 響きの終わりを見始める点も曲位置基準に保つ
/// - `total_samples`: 走査を同じだけ延長しないと末尾が `master_latency` ぶん欠ける
///
/// `master_latency == 0` (= PDC 無し) では恒等変換なので、既存挙動は変わらない。
fn shift_window_for_master_latency(
    master_latency: u32,
    write_start: u64,
    write_end: u64,
    total_samples: u64,
) -> (u64, u64, u64) {
    let l = u64::from(master_latency);
    (
        write_start.saturating_add(l),
        write_end.saturating_add(l),
        total_samples.saturating_add(l),
    )
}

/// [`render_loop`] の結果。sidecar が 2 種類あるのでタプルを畳んで名前を付ける。
struct RenderOutcome {
    frames_written: u64,
    env_sidecar: common::mod_sidecar::ModEnvSidecar,
    /// r.md #87: 動画書き出しが差す走行状態の遷移列 (`render_loop` の `video` が
    /// false のときは空)。
    launcher_sidecar: common::launcher_sidecar::LauncherSidecar,
    /// `docs/plan_daw_screen_mv.md` P4: 可視化 device が映す音 (`render_loop` の `video` で可視化があるときだけ)。
    vis_sidecar: Option<common::vis_sidecar::VisSidecar>,
    /// `true` = ユーザーが中断した (`AudioCommand::CancelExport`)。
    cancelled: bool,
}

/// 走査の物のうち、描画の器 (`RenderCtx`) が番地で指しうる物。持ち主は [`WalkOwner`] (heap に 1 つ置く)。
///
/// 器の referent は全部この heap の中か、これが持つ `Arc` の先に居る (`crate::audio_worker` の module doc の「窓」の
/// 規則: 器は走査のスレッドのスタックの値を指さない)。1 buffer を描く口は [`Self::render`] だけで、
/// `render_master_buffer` へ渡す借用は全部 `self` から取る — 走査の局所を器へ渡す口が無い。
struct Walk {
    song: Arc<Song>,
    /// live と同じく、描画は song の索引で lane / routing / node を引く (書き出し中 song は変わらないので 1 回)。
    song_index: common::song_index::SongIndex,
    schedule: Schedule,
    scratch: Vec<TrackScratch>,
    outs: Vec<crate::mixer::TrackOut>,
    meters: crate::graph::step::MasterMeters,
    master_l: Vec<f32>,
    master_r: Vec<f32>,
    /// r.md #129: master Limiter の状態は **書き出しごとに新品** (= 決定論的)。内蔵 device の状態も
    /// この走査で compile する schedule の新品の scratch に居る (live の `adopt_state_from` を通らない)。
    master_limiter: crate::native_dsp::MasterLimiterState,
    /// r.md #89: 変調の制御グリッド。**live engine と同じ 1 本** (`crate::mod_tick`、アーキ不変条件 6)。
    mod_tick: crate::mod_tick::ModTickRunner,
    /// `Schedule` の follower slot → 係数表の列 (live と同じ `FollowerMaps::cols`)。
    follower_cols: Vec<u16>,
    /// r.md #87: 行ごとの時間軸の供給元 (ランチャーの走行状態)。
    launcher: crate::launcher::LauncherRuntime,
    /// Phase 4 Step C-2: offline export 中は recording lane なし
    /// (= GUI が active gesture を持たない、 transport が freewheel)。
    recording_lanes: std::collections::HashSet<(u32, common::model::AutomationTarget)>,
    tables: BufferTables,
    /// `docs/plan_daw_screen_mv.md` P4 / §5.4: 可視化 device が映す音と画面の表示値の記録 (動画の前段だけ)。
    taps: ExportTaps,
}

/// 動画の後段のために取る記録 ([`render_loop`])。
#[derive(Clone, Copy)]
struct VideoRecords<'a> {
    /// 画面の表示値の記録先と、図のもとを録る device (`WavExportKind::Video::screen`)。
    live: Option<(&'a std::path::Path, &'a common::protocol::ScreenDevices)>,
}

/// buffer ごとに読み直す表 (live の notify thread が見るのと同じ wait-free の snapshot。この走査は off-RT なので
/// ArcSwap を load してよい)。
struct BufferTables {
    plugin_refs: Arc<PluginRefs>,
    worker: Option<Arc<WorkerRig>>,
    audio_renderer: Arc<AudioClipRenderer>,
}

impl BufferTables {
    fn load(engine_shared: &EngineShared, project: &ProjectShared) -> Self {
        Self {
            plugin_refs: project.plugin_refs.load_full(), // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
            worker: engine_shared.worker.load_full(), // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
            audio_renderer: project.audio_clip_renderer.load_full(), // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        }
    }
}

/// 応答しないので外されている plugin。
fn unresponsive_plugins(refs: &PluginRefs) -> impl Iterator<Item = u64> {
    refs.iter().filter(|(_, e)| e.quarantined.load(Ordering::Acquire)).map(|(&id, _)| id)
}

/// 1 buffer の transport (刻みが解いた値)。
struct BufferTransport {
    /// `write_end` を越えたら false = live の Stop と同じ状態 ([`render_loop`] の `tail_started`)。tail は減衰だけを録る。
    playing: bool,
    /// live 側 (engine.rs `current_bpm`) と同じ effective tempo。base `song.bpm` を渡すと、event 収集窓
    /// (frames×bpm/(60·SR)) とループ末尾の beat 累算 (effective tempo) が乖離し、tempo automation 中の書き出しで
    /// ノートが欠落 / 二重発音する。
    bpm: f32,
    /// [`crate::graph::step::BufferParams::tempo`]。
    tempo: crate::buffer_tempo::BufferTempo,
    playhead_beats: f64,
    /// buffer 頭の絶対サンプル位置 (フォロワーの刻み境界)。
    playhead: u64,
    /// 書き出す範囲の終わり ([`crate::graph::step::BlockEvents::ends_at`])。
    end_beat: f64,
}

/// [`Walk`] の唯一の持ち主。drop のとき、最後の描画の窓がまだ開いていれば中身を解放せずに忘れる (leak) — 生き残りが
/// 器を通して触りうる (`crate::audio_worker` の module doc の「窓」の規則: leak は referent を番地ごと持つ持ち主を忘れる
/// 形でだけ行う。live の `DeviceRt` の Drop が窓の開いた project を忘れるのと同じ形)。書き出しのスレッドは戻って
/// スタックを返すが、heap の中身は番地ごと残る。忘れるか解放するかを決めるのはこの Drop だけで、途中の `?` や panic の
/// unwind で抜けても窓の間は解放しない。中身は借用でだけ見せる (`Deref` / `DerefMut`) ので、値を持ち出して一部だけを
/// 残す口も無い。
struct WalkOwner(std::mem::ManuallyDrop<Box<Walk>>);

impl WalkOwner {
    fn new(walk: Walk) -> Self {
        Self(std::mem::ManuallyDrop::new(Box::new(walk)))
    }
}

impl std::ops::Deref for WalkOwner {
    type Target = Walk;
    fn deref(&self) -> &Walk {
        &self.0
    }
}

impl std::ops::DerefMut for WalkOwner {
    fn deref_mut(&mut self) -> &mut Walk {
        &mut self.0
    }
}

impl Drop for WalkOwner {
    fn drop(&mut self) {
        if self.0.lane_open() {
            return;
        }
        // SAFETY: 中身を落とすのはここだけで、この後 `self.0` に触らない。
        unsafe { std::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

impl Walk {
    /// 最後の描画 ([`Self::render`]) の stall の窓がまだ開いている (文脈を持ったまま走る runner が居る)。
    fn lane_open(&self) -> bool {
        self.tables.worker.as_deref().and_then(|rig| rig.pool.as_ref()).is_some_and(|pool| pool.lane_open(crate::audio_worker::EXPORT_LANE))
    }

    /// 今の値での、曲の後の響きの長さ。
    fn ring(&self, project: &ProjectShared, scope: RenderScope) -> Result<crate::graph::Ring> {
        let programs = self.schedule.track_programs.iter().chain([&self.schedule.master_program]);
        let natives = programs.flat_map(|p| &p.natives).map(|ns| (ns.device_id, ns.ring_frames())).collect();
        let tails = project.device_tails.load(); // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        let loading = project.loading_devices.load(); // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        crate::graph::song_ring(&self.song, &tails, &natives, &loading, scope)
            .map_err(|e| anyhow::anyhow!("export tail length failed: {e:?}"))
    }

    /// 1 buffer を live と同一の単一 render 経路 (§5: dispatch → schedule → master fx → master gain) で `master_l` /
    /// `master_r` の頭 `frames` に描く。器へ渡る借用は全部 `self` から取る (struct の doc)。
    fn render(
        &mut self,
        engine_shared: &EngineShared,
        project: &ProjectShared,
        sample_rate: u32,
        frames: usize,
        t: &BufferTransport,
    ) -> PoolRun {
        self.tables = BufferTables::load(engine_shared, project);
        let master_gain = f32::from_bits(project.master_gain.load(Ordering::Relaxed));
        render_master_buffer(
            &self.song,
            &self.song_index,
            &mut self.schedule,
            &mut self.scratch,
            crate::graph::step::BlockIo {
                outs: &mut self.outs,
                master_l: &mut self.master_l[..frames],
                master_r: &mut self.master_r[..frames],
                meters: &mut self.meters,
                events: crate::graph::step::BlockEvents { number: t.playhead, ends_at: Some(t.end_beat), ..crate::graph::step::BlockEvents::default() },
                cancelled: None,
                due: 0,
                next_slot: None,
            },
            &mut self.master_limiter,
            &self.tables.plugin_refs,
            self.tables.worker.as_deref(),
            &self.tables.audio_renderer,
            crate::graph::step::BufferParams {
                sample_rate,
                frames: frames as u32,
                playing: t.playing,
                any_solo: false,
                recording_lanes: &self.recording_lanes,
                current_bpm: t.bpm,
                tempo: t.tempo,
                playhead_beats: t.playhead_beats,
                // export (freewheel render) は loop しない。
                loop_region: common::model::LoopRegion::default(),
                mod_plane: self.mod_tick.plane(),
                follower_drive: self.mod_tick.follower_drive(&self.follower_cols, t.playhead),
                rows: self.launcher.rows(),
                // r.md #129: 書き出しは「聴き方・見方」を持たない = SC Listen の音も device scope への
                // 書き込みも WAV に乗らない (構造的な保証)。scope の書き先だけは動画の sidecar の記録へ差す
                // (音には触らない)。
                native_io: crate::graph::NativeIo {
                    scopes: self.taps.tap(),
                    ..crate::graph::NativeIo::default()
                },
                transpose: 0,
                master_gain,
            },
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_loop(
    engine_shared: &EngineShared,
    project: &ProjectShared,
    // `Arc` で受けるのは、走査の持ち主 ([`Walk`]) が曲を持つため (stall の窓が閉じないとき一緒に leak する)。
    song: &Arc<Song>,
    scope: RenderScope,
    sample_rate: u32,
    max_frames: usize,
    total_samples: u64,
    write_start: u64,
    write_end: u64,
    walk_start: u64,
    end_beat: f64,
    // `Some` = 動画の後段が読む記録も取る。
    video: Option<VideoRecords<'_>>,
    // stall の窓が閉じるのを待つ上限 (本番は [`WINDOW_CLOSE_TIMEOUT`])。
    window_close_timeout: std::time::Duration,
    sink: &mut dyn RenderSink,
    mut on_progress: impl FnMut(u64, u64, u64),
) -> Result<RenderOutcome> {
    // heap 確保はここで一度だけ (この走査は off-RT)。器は曲が要る分だけ (上限を置かない)。
    let mut scratch: Vec<TrackScratch> = song.tracks.iter().map(|_| TrackScratch::new()).collect();

    // Ensure every audio source is decoded before the offline walk. The
    // background decode worker (r.md #7) may not have finished, and the
    // per-buffer `audio_clip_renderer.load()` below would otherwise render an
    // undecoded source as silence. Export / bounce is freewheel, so a
    // synchronous full compile here is appropriate; it reuses already-decoded
    // buffers and publishes the full renderer for the live load to pick up.
    {
        let prev = project.audio_clip_renderer.load(); // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        let prev_ref: &crate::audio_clip_renderer::AudioClipRenderer = &prev;
        let project_dir = project
            .project_dir
            .load() // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
            .as_ref()
            .map(|a| (**a).clone());
        let recordings = project.recording_sources.load_full(); // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        if crate::audio_clip_renderer::has_undecoded_sources(
            song,
            prev_ref,
            &recordings,
            project_dir.as_deref(),
        ) {
            // publish の口は `publish_audio_clip_schedule` 一本 (SSoT)。生 store
            // だと generation guard を迂回し、export 中に届いた新 song 用の
            // renderer を古いもので上書きしてしまう (かつ
            // `last_published_generation` も進まないので stale が live に残る)。
            let generation = project
                .schedule_generation
                .load(std::sync::atomic::Ordering::Acquire);
            let full = crate::audio_clip_renderer::compile_audio_schedule(
                song,
                Some(prev_ref),
                &recordings,
                project_dir.as_deref(),
                sample_rate,
                true,
            );
            crate::project_ctl::publish_audio_clip_schedule(project, generation, full, sample_rate);
        }
    }

    // r.md #40: live 側は off-thread pool を RT へ配送するが、この walk 自体が
    // off-RT なので自前の `TrackScratch` に直接エンジンを積む (= live と同じ
    // `render_audio_events` を通す = 不変条件 #6)。 足りないと Stretch clip が
    // degrade 経路に落ちて書き出しだけ音が変わるので、ここで必ず揃える。
    {
        let renderer_g = project.audio_clip_renderer.load(); // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        for (track_idx, &needed) in renderer_g.engines_per_track.iter().enumerate() {
            let Some(ts) = scratch.get_mut(track_idx) else {
                break;
            };
            while ts.stretch_engines.len() < usize::from(needed)
                && ts.stretch_engines.len() < ts.stretch_engines.capacity()
            {
                let Some(engine) = crate::stretch_engine::StretchEngine::new(sample_rate) else {
                    tracing::error!(track_idx, "export: stretch engine の確保に失敗 (OOM?)");
                    break;
                };
                ts.stretch_engines.push(engine);
            }
        }
    }

    // Compile the routing schedule once for the whole render — same
    // structure as the live audio thread's cached schedule. PDC, group buses,
    // sidechains and master fx all flow from it via `render_master_buffer`.
    // PDC の入力 (device 単位の報告 latency) と読み込み中の device (r.md #131) は live publish と同じ表を読む
    // (`compile_schedule` は live / export 共通なので入力も共通)。GUI はオフライン描画を plugin の読み込みが全部
    // 確定するまで待ってから始める (`AppData::resume_after_plugin_loads`) ので、ここで表は空のはず。
    let device_latencies = project.device_latencies.load(); // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
    let schedule = compile_schedule(
        song,
        &device_latencies,
        &project.loading_devices.load(), // arch-lint: allow-arcswap-load (off-RT: 書き出しの走査スレッド)
        sample_rate,
        scope,
    )
    .map_err(|e| anyhow::anyhow!("export schedule compile failed: {e:?}"))?;

    // r.md #39: PDC 遅延ぶん書き出し窓を後ろへずらす (下の helper に理由を集約)。
    let song_start = write_start;
    let (write_start, write_end, total_samples) = shift_window_for_master_latency(
        schedule.master_latency_samples,
        write_start,
        write_end,
        total_samples,
    );

    // docs/plan_modulation.md §7: bake each `ModSource`'s follower envelope per
    // render buffer (keyed by beat) so the offline video render reproduces the
    // live preview's modulation. Written to a sidecar next to the WAV — but
    // only when a video render will consume it (`video`). A
    // standalone WAV export skips it (n_sources = 0 → no recording, no file):
    // the modulation is already baked into the rendered audio below regardless.
    // r.md #87 §3.6: 同じ理由でランチャーの走行状態も焼く — 動画書き出しは
    // フォローアクションがどこで次の列へ移ったかを知らないので、焼かないと
    // 「音は Scene2 へ移ったのに絵は Scene1 を延々ループ」になる。
    let mut launcher_sidecar = crate::launcher::sidecar::SidecarRecorder::new();
    let song_index = common::song_index::SongIndex::build(song);
    // r.md #89: 変調の制御グリッド。**live engine と同じ 1 本** (`crate::mod_tick`、
    // アーキ不変条件 6) を通すので、刻みの割り方も transport の進め方も
    // buffer 長 (export 1024 固定 / live は device 実測長) に依存しない。
    let mut mod_tick = crate::mod_tick::ModTickRunner::new();
    let plan = std::sync::Arc::new(common::mod_graph::build_plan(song, 1, |beat| {
        common::automation::beats_to_samples(song, sample_rate, beat) as f64 / f64::from(sample_rate.max(1))
    }));
    {
        let length_secs =
            common::automation::beats_to_samples(song, sample_rate, common::timing::song_end_beat(song))
                as f64
                / f64::from(sample_rate.max(1));
        let table = std::sync::Arc::new(common::mod_graph::ModPhaseTable::build(
            &plan,
            &common::mod_graph::PhaseInputs::of(&plan, song, sample_rate),
            length_secs,
        ));
        let _ = mod_tick.install(crate::mod_plan_publish::ModPlanDelivery::new(std::sync::Arc::clone(&plan)), walk_start);
        mod_tick.set_table(Some(table));
    }
    // r.md #89: 列のキーは `ModSource::id`。**値を出す面そのものから取る** —
    // `schedule.follower_keys` は `Song::mod_sources` の位置順、面は plan の
    // トポロジカル順なので、クロス変調で順序が変わると列と値が入れ替わる
    // (書き出した動画で別のソースの波形が絵を動かす)。
    let mut env_sidecar = common::mod_sidecar::ModEnvSidecar::new(if video.is_some() {
        mod_tick.publish_plane().ids().to_vec()
    } else {
        Vec::new()
    });
    // `Schedule` の follower slot ↔ plan slot の対応表 (live と同じ `FollowerMaps`)。
    let crate::mod_tick::FollowerMaps { cols: follower_cols, env_of_slot: follower_env_of_slot } =
        crate::mod_tick::FollowerMaps::build(&plan, &schedule.follower_keys);

    // Frame counter for the WAV output. The walk starts at `walk_start`
    // (= 0 for full / warm bounce so plugin state at `write_start` is built
    // up; = `write_start` for a cold range). Samples before `write_start` are
    // rendered but not written. A cold range that starts inside a note still
    // sounds it: the sequencer chases straddling notes (r.md #120), the same
    // as live playback from that position.
    let mut writer = TailWriter::new(write_end, total_samples, sample_rate);
    let mut playhead: u64 = walk_start;
    // A2 (r.md #8): beat 累算器。 live engine と同じく buffer 毎に current_bpm で
    // integrate して進める (= sample↔beat 対応が tempo automation に追従)。 曲中から
    // 始まる range 書き出しは walk_start に対応する beat で seed する。
    let mut playhead_beats = common::automation::samples_to_beats(song, sample_rate, walk_start);
    // r.md #89: 変調の位相と transport を走査開始位置で張る (範囲書き出しは曲頭
    // から始まらない)。live の seek と同じ `locate` を通すので、同じ位置から
    // 再生したときと位相が一致する。
    mod_tick.locate(song, &song_index, walk_start, playhead_beats, sample_rate);

    // r.md #87 (Q9 / §2.5): 書き出しは **今のランチャーの状態を反映する**。
    // 走査の先頭で `Track.launcher` / `AutomationLane.launcher` を一斉に撃った
    // 状態から始め、以降はフォローアクションが決定論的に進む
    // (乱数は `f(seed, 発火拍)` の純ハッシュ) ので、同じプロジェクトなら
    // 何度書き出しても同じファイルになる。走行位置を `Song` に保存しないのが
    // その前提 (§1.4)。r.md #161: フォローアクションの全体 off は聴き方の都合なので渡さない
    // (`set_follow_enabled` を呼ばない = 常に on で走る)。
    let mut launcher = crate::launcher::LauncherRuntime::for_song(song);
    launcher.arm_reseed();
    let live = video
        .and_then(|v| v.live)
        .map(|(path, devices)| {
            let fm4 = engine_shared.fm4_view.clone().map(|b| common::fm4_view::Fm4ViewRecorder::new(b, project.key, &devices.fm4));
            LiveRecorder::create(path, &devices.spectra, fm4, write_end.saturating_sub(write_start))
                .with_context(|| format!("failed to create {}", path.display()))
        })
        .transpose()?;
    let vis = video.and_then(|_| crate::export_vis::VisRecorder::for_song(song, sample_rate));
    let latency = schedule.tap_latency.clone();
    // ここから先、描画の器が指しうる物は全部この持ち主の中 (`Walk` / `WalkOwner` の doc)。
    let mut walk = WalkOwner::new(Walk {
        song: Arc::clone(song),
        song_index,
        schedule,
        scratch,
        outs: song.tracks.iter().map(|_| crate::mixer::TrackOut::new()).collect(),
        meters: crate::graph::step::MasterMeters::new(),
        master_l: vec![0.0; max_frames],
        master_r: vec![0.0; max_frames],
        master_limiter: crate::native_dsp::MasterLimiterState::new(),
        mod_tick,
        follower_cols,
        launcher,
        recording_lanes: std::collections::HashSet::new(),
        tables: BufferTables::load(engine_shared, project),
        taps: ExportTaps::new(vis, live, latency, song_start),
    });
    // グローバルローンチ量子化は engine と同じ値を使う (セルの `Global` の解決先)。
    // r.md #87: 生成と同じく `Song` が SSoT (engine.rs の同名変数と同じ理由)。
    // 書き出しは曲頭から freewheel で描き直すので、実行時の速報ではなく
    // 保存された値で決まる必要がある (= 同じプロジェクトなら同じファイル)。
    let global_launch_quantize = song.global_launch_quantize;
    // 走査が `write_end` を越えたか (= 曲 / 範囲の本体を描き終えたか)。
    //
    // ここから先は **減衰だけを録る区間**で、live で言えば「Stop を押した後」に
    // あたる。走査を続けるのはプラグインのリリースを取り込むためであって、
    // 音源を鳴らし続けるためではない。だから live の Stop と同じことをする —
    // 鳴っている note を全部 Off にし、以降の buffer は `playing = false` で描き、
    // トラックの行を黙らせる。
    //
    // これをやらないと、`RowPhase::Cell { looping: true }` の行は曲末と無関係に
    // 鳴り続けるので **響きの終わりが来ず、WAV が必ず上限まで伸びて末尾にループが
    // そのまま入る**。アレンジ側も同じで、範囲
    // 書き出しの tail には範囲の**続きの小節**がそのまま入っていた。
    // sink 側で `write_end` を切ると減衰まで消えるので、「鳴らすのをやめる」側で解く。
    let mut tail_started = false;
    // 本体の後、つながりに沿って響きが続く長さ。内蔵 device は、本体の最後に効いていた値で数える。
    let mut ring = crate::graph::Ring::default();

    // 描く前から外れていた plugin は知らせてある。描いている間に外れたら、音が抜けたまま成功にしない。
    let known_unresponsive: Vec<u64> = unresponsive_plugins(&walk.tables.plugin_refs).collect();
    walk.tables.plugin_refs.values().for_each(|e| e.missed.store(false, Ordering::Release));

    while playhead < total_samples {
        // User abort (`AudioCommand::CancelExport`). Checked before any
        // work this buffer so the render stops promptly; `run_export`
        // discards the partial WAV on the `cancelled = true` return.
        if engine_shared.export_cancel.load(Ordering::Acquire) {
            return Ok(RenderOutcome {
                frames_written: writer.written,
                env_sidecar,
                launcher_sidecar: launcher_sidecar.finish(),
                vis_sidecar: None,
                cancelled: true,
            });
        }
        let remaining = total_samples - playhead;
        let frames = (remaining as usize).min(max_frames);

        let w = &mut *walk;
        // 本体を描き終えた最初の buffer で 1 度だけ transport を止める (上の doc)。
        if !tail_started && playhead >= write_end {
            tail_started = true;
            ring = w.ring(project, scope)?;
            crate::mixer::queue_all_notes_off(&mut w.scratch);
            w.launcher.silence_tracks();
        }
        let playing = !tail_started;

        // r.md #89: この buffer の頭の transport を解く (live engine と同じ
        // `ModTickRunner`)。テンポも `next_mark` が解くので、
        // ここで `evaluate_song_tempo` を別に呼ぶと live と規則が食い違う。
        let head_mark = w.mod_tick.mark_at(playhead, sample_rate).context("the modulation walk lost its position")?;
        playhead_beats = head_mark.beat;
        let smoothed_current_bpm_freewheel = head_mark.bpm;

        // 行ごとの時間軸を live と同じ解き方で更新する (不変条件 6 — 片方だけ
        // 別経路にすると「聴こえた通りに書き出す」が成立しない)。
        let span = crate::launcher::runtime::BufferSpan::new(
            playhead_beats,
            smoothed_current_bpm_freewheel as f32,
            sample_rate,
            frames as u32,
        );
        let rows = w.launcher.update(song, &w.song_index, span, global_launch_quantize, playing);
        if video.is_some() {
            launcher_sidecar.record(rows, span);
        }
        // r.md #89: 行の供給元が決まってから刻みを回して、変調の値面を作る (live と同じ順番)。
        let block = crate::graph::notes::NoteBlock {
            song: Some(song),
            index: &w.song_index,
            playing,
            frames: frames as u32,
            clock: crate::sequencer::NoteClock {
                first_sample: playhead,
                beat: playhead_beats,
                wrapped: Default::default(),
                bpm: smoothed_current_bpm_freewheel as f32,
                sample_rate,
            },
            transpose: 0,
            chord_audition: None,
            events: crate::graph::step::BlockEvents { number: playhead, ends_at: Some(end_beat), ..crate::graph::step::BlockEvents::default() },
        };
        crate::graph::notes::run_modulation(
            &mut w.mod_tick,
            song,
            &w.schedule,
            &follower_env_of_slot,
            &mut w.scratch,
            rows,
            &w.recording_lanes,
            block,
        );
        let transport = BufferTransport {
            playing,
            bpm: smoothed_current_bpm_freewheel as f32,
            tempo: w.mod_tick.buffer_tempo(smoothed_current_bpm_freewheel as f32, playhead, frames as u32, sample_rate),
            playhead_beats,
            playhead,
            end_beat,
        };
        match w.render(engine_shared, project, sample_rate, frames, &transport) {
            PoolRun::Finished => {
                let lost = unresponsive_plugins(&w.tables.plugin_refs).find(|id| !known_unresponsive.contains(id));
                let name = |id: u64| song.plugin_by_id(id).map_or("", |p| p.name.as_str());
                if let Some(id) = lost {
                    anyhow::bail!("プラグイン {} が応答しなくなりました", name(id));
                }
                if let Some((&id, _)) = w.tables.plugin_refs.iter().find(|(_, e)| e.missed.load(Ordering::Acquire)) {
                    anyhow::bail!("プラグイン {} が途中で処理できなくなりました", name(id));
                }
            }
            // 描き切れなかった buffer を無音で書いて成功にしない。
            PoolRun::Stalled => anyhow::bail!("worker pool stalled while rendering offline"),
            PoolRun::InFlight => {
                // 文脈を持ったまま走る runner (生き残り) が居る (`render_master_buffer` の doc): 窓が閉じるのを有界に
                // 待ってから失敗で戻る。文脈が指す物 (全部 `walk` の中) は、窓が閉じていなければ持ち主の drop が忘れる
                // (`WalkOwner`) — 解放すると生き残りが解放済みに触り、待ち続けると書き出しの予約を持ったまま live が
                // 無音から戻らない。
                if let Some(rig) = w.tables.worker.as_deref() {
                    wait_window_closed(rig, window_close_timeout);
                }
                anyhow::bail!("worker pool stalled while rendering offline");
            }
        }

        // docs/plan_modulation.md §7: record this buffer's modulator values
        // (buffer 頭の刻みの値 — live engine が GUI へ publish するのと同じ点)
        // keyed by the block beat。動画は 30〜60fps でサンプルするので、刻み
        // (750Hz) ではなく buffer (≒50〜100Hz) の粒度で足りる。
        let mods = w.mod_tick.publish_plane();
        if env_sidecar.n_sources() > 0 {
            #[allow(clippy::cast_possible_truncation)]
            env_sidecar.push(playhead_beats as f32, mods.values());
        }

        let tracks = || song.tracks.iter().zip(&w.outs);
        let shown = || LiveBlock {
            frames,
            peaks: tracks().map(|(t, o)| (t.id, o.peak_l, o.peak_r)).collect(),
            readouts: w.meters.device_readouts(&w.outs).collect(),
            limiter_gr_db: w.meters.limiter_gr_db,
            voices: tracks().flat_map(|(t, o)| o.voices.iter().map(|v| (t.id, *v))).collect(),
            rows: w.launcher.shown_rows(span.end_beat()).collect(),
            mods: mods.clone(),
        };
        w.taps.record(shown, playhead).context("failed to record the screen's meters")?;

        let block_start = playhead;
        let block_end = playhead + frames as u64;

        // Hand only frames in [write_start, ∞) to the sink. When the block
        // straddles write_start (e.g. write_start = 12000, block =
        // [10000, 11500) → nothing; block = [10000, 13000) →
        // skip 0..2000, hand 2000..3000), the suffix is handed over.
        // Before write_start, the entire block is rendered (= plugin
        // state advances) but skipped from the output.
        if block_end > write_start {
            let local_start = ((write_start.saturating_sub(block_start)) as usize).min(frames);
            let (l, r) = (&mut w.master_l[local_start..frames], &mut w.master_r[local_start..frames]);
            writer.accept(block_start + local_start as u64, l, r, sink)?;
        }

        playhead += frames as u64;
        // r.md #89: 拍は **刻みが進める** — 次の iteration の頭で
        // `ModTickRunner::mark_at` が `next_mark` の規則で解いた値を
        // `playhead_beats` に入れる。ここで buffer 単位に足し込むと、
        // live (`engine.rs`) と規則が食い違って書き出しの拍軸だけずれる
        // (アーキ不変条件 6 — 刻みの割り方も進め方も 1 本)。

        // Report song-body render progress to the host (the caller's
        // sender throttles the actual IPC send). `done` caps at
        // `write_end` so the bar reaches 100 % at the song-body end; the
        // walk past `write_end` for the tail holds it there until the
        // export finalises.
        on_progress(playhead.min(write_end), write_end, writer.written);

        // 本体は無音でも切り詰めない (イントロや合間)。響きの長さが決まるのは、本体の後の最初の buffer。
        if tail_started && writer.finished(playhead, ring) {
            tracing::info!(playhead, write_end, frames_written = writer.written, ?ring, "the tail has died away, stopping export early");
            break;
        }
    }

    let vis = std::mem::take(&mut walk.taps).finish().context("failed to record the screen's meters")?;
    // docs/plan_modulation.md §7: hand the baked envelope sidecar back to
    // `run_export`, which owns the WAV path and persists it next to the WAV.
    // `false` = ran to completion (not cancelled).
    Ok(RenderOutcome {
        frames_written: writer.written,
        env_sidecar,
        launcher_sidecar: launcher_sidecar.finish(),
        vis_sidecar: vis.map(|vis| vis.finish(write_end.saturating_sub(write_start))),
        cancelled: false,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) mod latency;
    mod tail;

    #[test]
    fn no_master_latency_leaves_the_write_window_untouched() {
        // PDC 無しの曲では恒等変換 (既存挙動の回帰防止)。
        assert_eq!(
            shift_window_for_master_latency(0, 12_000, 96_000, 120_000),
            (12_000, 96_000, 120_000)
        );
    }

    #[test]
    fn master_latency_shifts_write_window_and_extends_the_walk() {
        // r.md #39: 書き始め・tail 判定・走査終端の 3 つを同じだけ後ろへ。
        // 走査を延ばさないと末尾が latency ぶん欠ける。
        let (ws, we, total) = shift_window_for_master_latency(4_096, 0, 96_000, 120_000);
        assert_eq!(ws, 4_096, "wav[0] は master[write_start + L] = 曲位置 write_start");
        assert_eq!(we, 100_096);
        assert_eq!(total, 124_096, "走査を L だけ延長して末尾を欠けさせない");
        // 書き出される長さは latency に依らず「要求された範囲」のまま。
        assert_eq!(total - ws, 120_000);
    }

    /// 120 BPM / 48kHz = 24,000 samples/beat の素の song。
    fn song(length_beats: f64) -> Song {
        Song { bpm: 120.0, length_beats, ..Song::default() }
    }

    /// r.md #129 §15.3 T16: 組み込み Comp / EQ / Bus Comp / Tone EQ と Limiter が ON の v38 fixture を
    /// offline render すると 2 回でビット一致する (内蔵 device と Limiter の状態は毎回新品)。SC Listen を
    /// 立てても書き出しは変わらない (書き出しは「聴き方」を持たない `NativeIo::default()` しか渡さない)。
    #[test]
    fn v38_fixture_renders_bit_identically_and_ignores_sc_listen() {
        struct Capture(Vec<f32>);
        impl RenderSink for Capture {
            fn accept(&mut self, l: &[f32], r: &[f32]) -> Result<()> {
                for (a, b) in l.iter().zip(r) {
                    self.0.push(*a);
                    self.0.push(*b);
                }
                Ok(())
            }
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../common/tests/fixtures");
        let song = common::project::load_project(dir.join("v38_strips.daw")).expect("v38 fixture").song;
        let lead_comp = song.tracks[0]
            .devices
            .iter()
            .find_map(|d| d.as_native().filter(|n| n.builtin && n.kind() == common::model::NativeKind::Comp))
            .expect("Lead の組み込み Comp")
            .id;
        let engine = EngineShared::new();
        let render = |listen: u64| {
            let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
            project.project_dir.store(Some(Arc::new(dir.clone())));
            project.sc_listen_device.store(listen, Ordering::Release);
            let span = RenderSpan::RangeCold { start_beat: 0.0, end_beat: 4.0 };
            let win = RenderWindow::resolve(&song, 48_000, span, false).expect("window");
            let mut sink = Capture(Vec::new());
            let outcome = render_loop(
                &engine,
                &project,
                &Arc::new(song.clone()),
                RenderScope::Mix,
                48_000,
                common::process_data::MAX_FRAMES,
                win.total_samples,
                win.write_start,
                win.write_end,
                win.walk_start,
                win.end_beat,
                None,
                WINDOW_CLOSE_TIMEOUT,
                &mut sink,
                |_, _, _| {},
            )
            .expect("render");
            assert!(!outcome.cancelled);
            sink.0
        };
        let first = render(0);
        let peak = first.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.01, "fixture の音声クリップが鳴っている (無音だとビット一致が自明に通る): {peak}");
        assert!(first.iter().zip(render(0)).all(|(a, b)| a.to_bits() == b.to_bits()), "2 回の書き出しがビット一致");
        let listened = render(lead_comp);
        assert_eq!(first.len(), listened.len());
        assert!(first.iter().zip(listened).all(|(a, b)| a.to_bits() == b.to_bits()), "Listen は書き出しに乗らない");
    }

    #[test]
    fn 全曲は曲末まで書いて減衰ぶん走査を延ばす() {
        let w = RenderWindow::resolve(&song(16.0), 48_000, RenderSpan::Full, true).unwrap();
        assert_eq!((w.write_start, w.write_end, w.walk_start), (0, 384_000, 0));
        // 走査は write_end + TAIL_MAX_SECONDS。
        assert_eq!(w.total_samples, 384_000 + 48_000 * TAIL_MAX_SECONDS);
    }

    #[test]
    fn 全曲は_length_beats_より後ろのクリップまで書く() {
        let mut s = song(16.0);
        let mut track = common::model::Track::default();
        track.clips.push(common::model::Clip { start_beat: 40.0, length_beats: 8.0, ..Default::default() });
        s.tracks.push(track);
        let w = RenderWindow::resolve(&s, 48_000, RenderSpan::Full, true).unwrap();
        assert_eq!(w.write_end, 48 * 24_000);
    }

    #[test]
    fn cold_範囲は先頭から走り_解析では減衰を測らない() {
        let s = song(64.0);
        let span = RenderSpan::RangeCold { start_beat: 8.0, end_beat: 24.0 };
        // 書き出し (tail あり)。
        let wav = RenderWindow::resolve(&s, 48_000, span, true).unwrap();
        assert_eq!((wav.write_start, wav.write_end), (192_000, 576_000));
        assert_eq!(wav.walk_start, 192_000, "cold は範囲の先頭から走る");
        assert_eq!(wav.total_samples, 576_000 + 48_000 * TAIL_MAX_SECONDS);
        // 解析 (tail なし) — r.md #54: 範囲ちょうどで止める。
        let an = RenderWindow::resolve(&s, 48_000, span, false).unwrap();
        assert_eq!(an.total_samples, an.write_end, "解析が範囲外の減衰まで測っている");
        assert_eq!(
            an.write_end - an.write_start,
            384_000,
            "測定長 = 16 拍 = 8 秒ぶんのフレーム"
        );
    }

    #[test]
    fn warm_範囲は曲頭から走ってプラグイン状態を温める() {
        let w = RenderWindow::resolve(
            &song(64.0),
            48_000,
            RenderSpan::RangeWarm { start_beat: 8.0, end_beat: 24.0 },
            true,
        )
        .unwrap();
        assert_eq!((w.write_start, w.write_end), (192_000, 576_000));
        assert_eq!(w.walk_start, 0, "warm は 0 から走らないとプラグインが温まらない");
    }

    #[test]
    fn 壊れた入力は走査せず失敗させる() {
        let s = song(64.0);
        // 逆順の範囲。
        assert!(
            RenderWindow::resolve(
                &s,
                48_000,
                RenderSpan::RangeCold { start_beat: 24.0, end_beat: 8.0 },
                false
            )
            .is_err()
        );
        // bpm が 0 以下 (拍→サンプル換算が定義できない)。
        let bad = Song { bpm: 0.0, ..song(16.0) };
        assert!(RenderWindow::resolve(&bad, 48_000, RenderSpan::Full, true).is_err());
    }

    #[test]
    fn 空範囲は_0_フレームとして通す() {
        // 「測るものが無い」は失敗ではない (GUI 側が事前に弾くが、engine も壊れない)。
        let w = RenderWindow::resolve(
            &song(16.0),
            48_000,
            RenderSpan::RangeCold { start_beat: 4.0, end_beat: 4.0 },
            false,
        )
        .unwrap();
        assert_eq!(w.write_start, w.write_end);
        assert_eq!(w.total_samples, w.walk_start, "空範囲で走査ループが 1 度も回らない");
    }

    /// L / R を別々に受け取る sink。
    #[derive(Default)]
    pub(crate) struct StereoCapture {
        pub l: Vec<f32>,
        pub r: Vec<f32>,
    }

    impl RenderSink for StereoCapture {
        fn accept(&mut self, l: &[f32], r: &[f32]) -> Result<()> {
            self.l.extend_from_slice(l);
            self.r.extend_from_slice(r);
            Ok(())
        }
    }

    const BOUNCE_SR: u32 = 48_000;

    /// 曲の mix (`RenderScope::Mix`) を `[start, end)` 拍だけ描く (clip bounce と同じく曲頭から温める)。
    fn render_mix(song: &Song, start_beat: f64, end_beat: f64) -> StereoCapture {
        render_mix_on(&EngineShared::new(), song, start_beat, end_beat)
    }

    /// `engine` の worker rig (無ければ直列経路) で書き出す。
    fn render_mix_on(engine: &EngineShared, song: &Song, start_beat: f64, end_beat: f64) -> StereoCapture {
        render_mix_with(engine, &crate::graph::DeviceLatencies::new(), song, start_beat, end_beat)
    }

    /// device の報告 latency (`latencies`、PDC の入力) も与えて書き出す。
    pub(crate) fn render_mix_with(
        engine: &EngineShared,
        latencies: &crate::graph::DeviceLatencies,
        song: &Song,
        start_beat: f64,
        end_beat: f64,
    ) -> StereoCapture {
        let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
        project.device_latencies.store(Arc::new(latencies.clone()));
        render_mix_in(engine, &project, song, start_beat, end_beat)
    }

    /// compile の入力 (報告 latency / 読み込み中の device) を載せた `project` で書き出す。
    pub(crate) fn render_mix_in(engine: &EngineShared, project: &ProjectShared, song: &Song, start_beat: f64, end_beat: f64) -> StereoCapture {
        render_span(engine, project, song, RenderSpan::RangeWarm { start_beat, end_beat }, false)
    }

    /// `tail` なら、範囲の後の減衰も描く。
    fn render_span(engine: &EngineShared, project: &ProjectShared, song: &Song, span: RenderSpan, tail: bool) -> StereoCapture {
        let win = RenderWindow::resolve(song, BOUNCE_SR, span, tail).expect("window");
        let mut sink = StereoCapture::default();
        let outcome = render_loop(
            engine,
            project,
            &Arc::new(song.clone()),
            RenderScope::Mix,
            BOUNCE_SR,
            common::process_data::MAX_FRAMES,
            win.total_samples,
            win.write_start,
            win.write_end,
            win.walk_start,
            win.end_beat,
            None,
            WINDOW_CLOSE_TIMEOUT,
            &mut sink,
            |_, _, _| {},
        )
        .expect("render");
        assert!(!outcome.cancelled);
        sink
    }

    /// トラック 1 本の曲 (`comp` なら内蔵 Comp を強く掛ける)。素材は L と R で振幅も周波数も違うサイン波
    /// (pan の左右差と Comp の効き方が測れる)。焼くクリップは 1..3 拍で、その住所を返す。
    fn bounce_source_song(dir: &std::path::Path, volume: f32, pan: f32, comp: bool) -> (Song, common::model::ClipKey) {
        use common::model::*;
        let wav = dir.join("source.wav");
        let spec = WavSpec { channels: 2, sample_rate: BOUNCE_SR, bits_per_sample: 32, sample_format: SampleFormat::Float };
        let mut writer = WavWriter::create(&wav, spec).expect("source wav");
        for i in 0..BOUNCE_SR * 2 {
            let t = i as f32 / BOUNCE_SR as f32;
            writer.write_sample(0.6 * (std::f32::consts::TAU * 220.0 * t).sin()).expect("write");
            writer.write_sample(0.3 * (std::f32::consts::TAU * 330.0 * t).sin()).expect("write");
        }
        writer.finalize().expect("finalize");
        let mut song = song(8.0);
        let source_id = song.alloc_audio_source_id();
        song.media.audio_sources.insert(
            source_id,
            AudioSource {
                path: AudioSourcePath::Absolute(wav),
                sample_rate: BOUNCE_SR,
                channels: 2,
                frames: u64::from(BOUNCE_SR) * 2,
                original_bpm: None,
                root_key: None,
            },
        );
        let event = AudioEvent {
            id: 1,
            source_id,
            event_length_beats: 4.0,
            source_end_frames: u64::from(BOUNCE_SR) * 2,
            stretch_mode: StretchMode::Raw,
            ..AudioEvent::default()
        };
        let content_id =
            song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), "src".into());
        let mut track = Track { id: song.alloc_track_id(), ..Track::default() };
        (track.volume, track.pan) = (volume, pan);
        if comp {
            let comp_id = song.alloc_device_id();
            let mut comp = NativeDevice::new_added(NativeKind::Comp, comp_id, 2);
            if let NativeParams::Comp(c) = &mut comp.params {
                (c.threshold_db, c.ratio, c.makeup_db) = (-24.0, 8.0, 6.0);
            }
            track.devices.push(Device::Native(comp));
        }
        let track_id = track.id;
        song.tracks.push(track);
        let clip = Clip { start_beat: 1.0, length_beats: 2.0, content_id, ..Clip::default() };
        let clip_id = song.place_clip(track_id, clip).expect("track");
        song.enforce_edit_invariants();
        (song, ClipKey { track_id, clip_id })
    }

    /// 製品の Bounce (with FX) と同じ操作列: `Song::isolated_track` → engine の書き出し (`PostFx`) →
    /// `Song::add_baked_audio` → `Song::place_bounce_with_fx` → 編集後の不変条件。
    fn bounce_with_fx(song: &Song, source: common::model::ClipKey, dir: &std::path::Path) -> Song {
        let clip = song.clip_by_key(source).expect("source clip").clone();
        let window = (clip.start_beat, clip.start_beat + clip.length_beats);
        let baked_path = dir.join("baked.wav");
        let engine = Arc::new(EngineShared::new());
        let project = Arc::new(ProjectShared::new(common::protocol::ProjectKey(1), 0));
        let isolated = song.isolated_clip(source).expect("isolated");
        let span = RenderSpan::RangeWarm { start_beat: window.0, end_beat: window.1 };
        let scope = RenderScope::PostFx;
        let max = common::process_data::MAX_FRAMES;
        let outcome =
            run_export(baked_path.clone(), engine, project, isolated, BOUNCE_SR, max, span, scope, WavExportKind::Audio, |_, _, _| {})
                .expect("bake");
        let mut bounced = song.clone();
        let wav = common::model::BakedWav {
            path: common::model::AudioSourcePath::Absolute(baked_path),
            sample_rate: BOUNCE_SR,
            frames: outcome.frames,
        };
        let (_, content) = bounced.add_baked_audio(wav, window, clip.content_offset_beats, false);
        let content_id = bounced.alloc_content(common::model::ClipContent::Audio(content), "baked".into());
        let baked = common::model::Clip { content_id, ..clip };
        bounced.place_bounce_with_fx(source.track_id, "FX".into(), vec![(source.clip_id, baked)]).expect("placed");
        bounced.enforce_edit_invariants();
        bounced
    }

    /// 2 つの mix の L / R それぞれのピークと RMS が 0.05 dB 以内で一致する。
    fn assert_same_sound(case: &str, original: &StereoCapture, after: &StereoCapture) {
        let db = |x: f32| 20.0 * x.max(1e-9).log10();
        let peak = |s: &[f32]| s.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt();
        assert!(peak(&original.l) > 0.05, "{case}: 元の mix が鳴っている");
        for (ch, a, b) in [("L", &original.l, &after.l), ("R", &original.r, &after.r)] {
            assert_eq!(a.len(), b.len(), "{case} {ch}: 同じ区間");
            let (dp, dr) = (db(peak(b)) - db(peak(a)), db(rms(b)) - db(rms(a)));
            assert!(dp.abs() < 0.05 && dr.abs() < 0.05, "{case} {ch}: ピーク差 {dp:.3} dB / RMS 差 {dr:.3} dB");
        }
    }

    pub(crate) fn bounce_temp_dir(case: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("daw01_bounce_fx_parity_{}_{case}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// Bounce with FX は元と同じ音で鳴る (r.md #129): 元トラックを鳴らした mix と、そのクリップを焼いて新しいトラックに
    /// 置いた後の mix を同じ区間で描き、L / R それぞれのピークと RMS が一致する。焼く段がフェーダーを含むと、写した
    /// フェーダーでもう一度掛かる (pan を振ると振った側が最大 +3 dB、volume 0.5 で -6 dB)。device チェーンを焼かないと
    /// Comp が消える。
    #[test]
    fn bounce_with_fx_sounds_like_the_original_track() {
        for (volume, pan) in [(1.0, 0.0), (1.0, -0.6), (0.5, 0.0)] {
            let case = format!("volume {volume} / pan {pan}");
            let dir = bounce_temp_dir(&format!("{volume}_{pan}"));
            let (song, source) = bounce_source_song(&dir, volume, pan, true);
            let bounced = bounce_with_fx(&song, source, &dir);
            assert_same_sound(&case, &render_mix(&song, 1.0, 3.0), &render_mix(&bounced, 1.0, 3.0));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// 画面の表示値と可視化の記録は、同じ位置の WAV の音を測ったもの: 経路の遅延がトラックごと / device ごとに違っても、
    /// 曲の途中から書き出しても、そこで鳴っている音と一致する。曲の側の値は遅延でずれない。
    #[test]
    fn the_recorded_meters_match_the_written_wav() {
        use common::live_sidecar::{LiveReader, LiveValue, sidecar_path};
        use common::model::{Device, NativeDevice, NativeKind};
        const LATENCY: u32 = 1500;
        const BLOCK: usize = common::process_data::MAX_FRAMES;
        let dir = bounce_temp_dir("live_record");
        let (mut song, _) = bounce_source_song(&dir, 1.0, 0.0, false);
        // 同じ音のトラックが 2 本: 遅れない方と、遅れる plugin の前後に EQ のある方。混ざった音は 1 本の 2 倍。
        let mut late = song.tracks[0].clone();
        (late.id, late.name) = (song.tracks[0].id + 1, "late".into());
        song.ids.next_track_id = late.id + 1;
        let ids: Vec<u64> = (0..4).map(|_| song.alloc_device_id()).collect();
        let eq = |id| Device::Native(NativeDevice::new_added(NativeKind::Eq, id, 2));
        song.tracks[0].devices = vec![eq(ids[0])];
        late.devices = vec![eq(ids[1]), Device::Plugin(unloaded_plugin(ids[3])), eq(ids[2])];
        let tracks = [song.tracks[0].id, late.id];
        song.tracks.push(late);
        let path = dir.join("out.wav");
        let wav = export_video(song, [(ids[3], LATENCY)].into(), &path, ids[..3].to_vec());

        // plugin は走らないので素通しだが、音は報告した遅れの分だけ遅れ、補償で元の位置に戻る。
        // その音を、記録と同じ位置に置いた区間の最大と比べる。
        let wav: Vec<f32> = wav.into_iter().step_by(2).collect();
        let mut got: Vec<(i64, LiveValue)> = Vec::new();
        LiveReader::open(&sidecar_path(&path)).unwrap().advance(i64::MAX, |at, v| got.push((at, v))).unwrap();
        assert!(got.is_sorted_by_key(|(at, _)| *at));
        let ends = |want: u32| {
            got.iter().filter_map(move |(at, v)| match v {
                LiveValue::Track { id, .. } if *id == want => Some(*at),
                _ => None,
            })
        };
        let (block, late) = (BLOCK as i64, i64::from(LATENCY));
        assert_eq!(ends(tracks[0]).next(), Some(block), "遅れないトラックは最初のブロックから出る");
        assert_eq!(ends(tracks[1]).next(), Some(2 * block - late));
        // EQ を通った音の始まり (遅れの前 / 後)。どれも WAV の頭から切れ目なく並ぶ。
        let heard = |want: u64| -> Vec<[f32; 2]> {
            let mut sound: Vec<[f32; 2]> = Vec::new();
            for (at, v) in &got {
                if let LiveValue::Scope(s) = v
                    && s.device_id == want
                {
                    sound.extend(s.frames());
                    assert_eq!(*at, sound.len() as i64, "音は途切れずに続く");
                }
            }
            sound
        };
        let (direct, before, after) = (heard(ids[0]), heard(ids[1]), heard(ids[2]));
        assert!(direct.len() > wav.len() / 2);
        let same = |a: f32, b: f32| (a - b).abs() < 2e-3;
        assert!(direct.iter().zip(&before).all(|(a, b)| same(a[0], b[0])), "遅れる plugin の前は遅れない");
        assert!(direct.iter().zip(&after).all(|(a, b)| same(a[0], b[0])), "後ろも元の位置に揃う");
        let mix = |i: usize| direct[i][0] + after[i][0];
        assert!((0..after.len().min(wav.len())).all(|i| same(mix(i), wav[i])), "同じ位置の WAV の音");
        // 曲の側の値は、頭のコマから曲の位置のまま。
        let song_at: Vec<i64> =
            got.iter().filter(|(_, v)| matches!(v, LiveValue::Song { .. })).map(|(at, _)| *at).collect();
        assert_eq!(song_at[..3], [0, block, 2 * block]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// テスト用の、読み込まれない plugin (音は素通し)。報告 latency の会計だけに効く。
    fn unloaded_plugin(id: u64) -> common::model::PluginInstance {
        use common::port_config::PortConfig;
        let ports = PortConfig { has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
        common::model::PluginInstance {
            id,
            ..common::model::PluginInstance::with_ports("test.latent".into(), common::plugin_format::PluginFormat::Clap, ports)
        }
    }

    /// 動画の前段と同じ形で 1..3 拍を書き出し、WAV の音 (L, R の交互) を返す (記録は `path` の隣)。
    fn export_video(song: Song, latencies: crate::graph::DeviceLatencies, path: &std::path::Path, spectra: Vec<u64>) -> Vec<f32> {
        let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
        project.device_latencies.store(Arc::new(latencies));
        let screen = common::protocol::ScreenDevices { spectra, fm4: Vec::new() };
        export_screen(EngineShared::new(), project, song, path, screen, |_, _, _| {});
        hound::WavReader::open(path).unwrap().into_samples::<f32>().map(Result::unwrap).collect()
    }

    fn export_screen(
        engine: EngineShared,
        project: ProjectShared,
        song: Song,
        path: &std::path::Path,
        screen: common::protocol::ScreenDevices,
        on_progress: impl FnMut(u64, u64, u64),
    ) {
        run_export(
            path.to_path_buf(),
            Arc::new(engine),
            Arc::new(project),
            song,
            BOUNCE_SR,
            common::process_data::MAX_FRAMES,
            RenderSpan::RangeCold { start_beat: 1.0, end_beat: 3.0 },
            RenderScope::Mix,
            WavExportKind::Video { paced: false, screen: Some(screen) },
            on_progress,
        )
        .expect("export");
    }

    /// 鳴っている FM4 の中身は、描いたブロックの終わりに載る。音が遅れて出る FM4 は、その音が WAV に載る位置に置き、頭の
    /// ブロックに掛かるものは頭にも置く (その間のコマが無音の図にならない)。FM4 の代わりに、描き終えるたびに書く
    /// (載るのは次のブロック)。
    #[test]
    fn the_sounding_fm4_is_recorded_where_it_is_heard() {
        use common::fm4_view::{Fm4View, Fm4ViewBridge};
        use common::live_sidecar::{LiveReader, LiveValue, sidecar_path};
        const BLOCK: i64 = common::process_data::MAX_FRAMES as i64;
        let sounding = |level: f32| {
            let mut view = Fm4View { n_voices: 1, ..Fm4View::default() };
            view.voices[0].env[0] = level;
            view
        };
        // FM4 の手前に、`latency` だけ遅れるプラグインがある。
        let recorded = |name: &str, latency: u32| {
            let dir = bounce_temp_dir(name);
            let (mut song, _) = bounce_source_song(&dir, 1.0, 0.0, false);
            let (before, fm4) = (song.alloc_device_id(), song.alloc_device_id());
            song.tracks[0].devices = [before, fm4].map(|id| common::model::Device::Plugin(unloaded_plugin(id))).into();
            let bridge = Fm4ViewBridge::create(&format!("daw_01_fm4_{name}_{}", std::process::id())).unwrap();
            let bridge = Arc::new(bridge);
            let engine = EngineShared { fm4_view: Some(Arc::clone(&bridge)), ..EngineShared::new() };
            let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
            project.device_latencies.store(Arc::new([(before, latency)].into()));
            let (key, path) = (project.key, dir.join("out.wav"));
            let mut levels = [0.5, 0.25, 0.25].into_iter();
            let host = |_, _, _| {
                if let Some(level) = levels.next() {
                    bridge.publish(key, fm4, || sounding(level));
                }
            };
            let screen = common::protocol::ScreenDevices { spectra: Vec::new(), fm4: vec![fm4] };
            export_screen(engine, project, song, &path, screen, host);
            let mut got = Vec::new();
            let mut reader = LiveReader::open(&sidecar_path(&path)).unwrap();
            let record = |at: i64, v: LiveValue| {
                if let LiveValue::Fm4 { id, view } = v {
                    assert_eq!(id, fm4);
                    got.push((at, *view));
                }
            };
            reader.advance(i64::MAX, record).unwrap();
            bridge.publish(key, fm4, || panic!("書き出しの後に中身を作った"));
            let _ = std::fs::remove_dir_all(&dir);
            got
        };
        let silent = Fm4View::default();
        let on_time = [(2 * BLOCK, sounding(0.5)), (3 * BLOCK, sounding(0.25)), (5 * BLOCK, silent)];
        assert_eq!(recorded("live_fm4", 0), on_time);
        // 2 ブロックと 8 サンプル遅れる: 1 つ目は頭より前の音、2 つ目は頭のブロックの音。
        let late = u32::try_from(2 * BLOCK + 8).unwrap();
        let heard = [(0, sounding(0.5)), (0, sounding(0.25)), (BLOCK - 8, sounding(0.25)), (3 * BLOCK - 8, silent)];
        assert_eq!(recorded("live_fm4_late", late), heard);
    }

    /// 可視化の音は、合流先に揃えた後のトラック出力 / master の和を、WAV と同じ位置に置いたもの: 遅れの違うトラックが
    /// group と master で合流しても、トラックごとの音の和と master の音がどちらも WAV になる。
    #[test]
    fn the_recorded_visualizer_sound_matches_the_written_wav() {
        use common::model::{Device, PluginInstance, Track};
        use common::vis_sidecar::VisSidecar;
        let dir = bounce_temp_dir("vis_record");
        let (mut song, _) = bounce_source_song(&dir, 0.5, 0.0, false);
        let source = song.tracks.remove(0);
        let vis = |id| {
            let format = common::plugin_format::PluginFormat::Builtin;
            PluginInstance { id, ..PluginInstance::new("builtin.video.vis_spectrum".into(), format) }
        };
        let ids: Vec<u64> = (0..6).map(|_| song.alloc_device_id()).collect();
        let mut watch_master = vis(ids[3]);
        watch_master.param_values.insert(common::video_fx::vis_param::MASTER, 1.0);
        let group = Track { id: song.alloc_track_id(), ..Track::default() };
        let mut add = |parent: Option<u32>, devices: Vec<Device>| {
            let id = song.alloc_track_id();
            song.tracks.push(Track { id, parent_group_id: parent, devices, ..source.clone() });
        };
        // group の中に遅れないトラックと 1500 遅れるトラック、外に 4000 遅れるトラック。
        add(Some(group.id), vec![Device::Plugin(vis(ids[0])), Device::Plugin(watch_master)]);
        add(Some(group.id), vec![Device::Plugin(vis(ids[1])), Device::Plugin(unloaded_plugin(ids[4]))]);
        add(None, vec![Device::Plugin(unloaded_plugin(ids[5])), Device::Plugin(vis(ids[2]))]);
        song.tracks.push(group);
        let path = dir.join("out.wav");
        let wav = export_video(song, [(ids[4], 1500), (ids[5], 4000)].into(), &path, Vec::new());
        let wav: Vec<f32> = wav.as_chunks::<2>().0.iter().map(|f| 0.5 * (f[0] + f[1])).collect();

        let side = VisSidecar::read(&VisSidecar::sidecar_path(&path)).unwrap();
        let sound = |id: u64| {
            let (_, s) = side.taps.iter().find(|(tap, _)| *tap == id).expect("記録がある");
            s.iter().map(|s| f32::from(*s) / f32::from(i16::MAX)).collect::<Vec<_>>()
        };
        let range = usize::try_from(side.range_len).unwrap();
        let same = |a: f32, b: f32| (a - b).abs() < 2e-3;
        let master = sound(ids[3]);
        assert!(wav[..range].iter().any(|s| s.abs() > 0.1), "鳴っている");
        assert!((0..range).all(|i| same(master[i], wav[i])), "master の音");
        let tracks = [sound(ids[0]), sound(ids[1]), sound(ids[2])];
        assert!((0..range).all(|i| same(tracks.iter().map(|t| t[i]).sum(), wav[i])), "トラックごとの音の和");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// パラアウトの楽器兼 group では、子と合流する前の device は子の遅れを待たずに走り、後の device は合流した音を受ける。
    /// 子が無音なら、どちらの記録も WAV の音と同じ位置に並ぶ。
    #[test]
    fn the_recorded_meters_of_an_instrument_group_match_the_written_wav() {
        use common::live_sidecar::{LiveReader, LiveValue, sidecar_path};
        use common::model::{AuxOutputRoute, Device, NativeDevice, NativeKind, Track};
        let dir = bounce_temp_dir("live_record_paraout");
        let (mut song, _) = bounce_source_song(&dir, 1.0, 0.0, false);
        let ids: Vec<u64> = (0..4).map(|_| song.alloc_device_id()).collect();
        let eq = |id| Device::Native(NativeDevice::new_added(NativeKind::Eq, id, 2));
        let child = song.alloc_track_id();
        let mut instrument = unloaded_plugin(ids[1]);
        instrument.aux_outputs = vec![None, Some(AuxOutputRoute::to_track(child))];
        song.tracks[0].devices = vec![eq(ids[0]), Device::Plugin(instrument), eq(ids[2])];
        let parent_group_id = Some(song.tracks[0].id);
        let devices = vec![Device::Plugin(unloaded_plugin(ids[3]))];
        song.tracks.push(Track { id: child, parent_group_id, devices, ..Track::default() });
        let path = dir.join("out.wav");
        let wav = export_video(song, [(ids[3], 1500)].into(), &path, vec![ids[0], ids[2]]);

        let mut sound = [Vec::new(), Vec::new()];
        LiveReader::open(&sidecar_path(&path))
            .unwrap()
            .advance(i64::MAX, |at, v| {
                let LiveValue::Scope(s) = v else { return };
                let heard = &mut sound[usize::from(s.device_id == ids[2])];
                heard.extend(s.frames());
                assert_eq!(at, heard.len() as i64, "音は途切れずに続く");
            })
            .unwrap();
        assert!(wav.iter().any(|s| s.abs() > 0.1), "鳴っている");
        for (heard, place) in sound.iter().zip(["合流の前", "合流の後"]) {
            assert!(heard.len() > wav.len() / 4, "{place}");
            assert!(heard.iter().zip(wav.as_chunks::<2>().0).all(|(a, b)| (a[0] - b[0]).abs() < 2e-3), "{place}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 焼いたクリップを伸ばすと、隠れていた減衰 tail (リバーブの余韻) が鳴る。伸ばさなければ鳴らない。
    #[test]
    fn extending_a_bounced_clip_plays_its_decay_tail() {
        use common::model::{Device, NativeDevice, NativeKind};
        let dir = bounce_temp_dir("tail");
        let (mut song, source) = bounce_source_song(&dir, 1.0, 0.0, false);
        let reverb = song.alloc_device_id();
        let track = song.track_by_id_mut(source.track_id).expect("track");
        track.devices.push(Device::Native(NativeDevice::new_added(NativeKind::Reverb, reverb, 1)));
        let mut bounced = bounce_with_fx(&song, source, &dir);
        let after_clip = |song: &Song| peak(&render_mix(song, 3.1, 3.6));
        assert!(after_clip(&bounced) < 1e-6, "窓の外は鳴らない");
        let track = bounced.tracks.iter().find(|t| t.id != source.track_id).expect("baked track");
        let baked = common::model::ClipKey { track_id: track.id, clip_id: track.clips[0].id };
        assert!(bounced.trim_clip(baked, |clip| clip.length_beats += 2.0));
        assert!(after_clip(&bounced) > 1e-3, "余韻: {}", after_clip(&bounced));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ランチャーのセルもアレンジのクリップと同じように焼ける: 撃ったセルを 2 周鳴らした mix が、焼いた後も同じ。
    /// 焼いた音は新しいトラックの同じ列にセルとして入り、元が鳴っていれば鳴っている状態も引き継ぐ。アレンジには別の
    /// 音 (曲頭から 4 拍、セルは 2 拍) を置いてあるので、アレンジを焼くと長さも音量も合わない。
    #[test]
    fn bounce_with_fx_of_a_cell_sounds_like_the_cell() {
        use common::model::{AudioEvent, Clip, ClipContent, LaunchSettings, RowPlayback, SessionClip};
        let dir = bounce_temp_dir("cell");
        // Comp は掛けない: ループの 2 周目は、元なら 1 周目の GR を引き継ぎ、焼いた音なら頭から掛かり直す。
        let (mut song, source) = bounce_source_song(&dir, 0.5, -0.6, false);
        let mut quiet = song.content_by_key(source).expect("content").clone();
        if let ClipContent::Audio(a) = &mut quiet {
            a.events = vec![AudioEvent { gain_db: -20.0, ..a.events[0].clone() }];
        }
        let quiet = song.alloc_content(quiet, "arrangement".into());
        let scene_id = song.push_scene();
        let track = song.track_by_id_mut(source.track_id).expect("track");
        let clip = Clip { start_beat: 0.0, ..track.clips.remove(0) };
        track.put_session_clip(SessionClip { scene_id, clip: clip.clone(), launch: LaunchSettings::default() });
        track.launcher = RowPlayback::Launcher { clip_id: source.clip_id };
        song.place_clip(source.track_id, Clip { id: 0, length_beats: 4.0, content_id: quiet, ..clip });
        song.enforce_edit_invariants();

        let bounced = bounce_with_fx(&song, source, &dir);
        assert_same_sound("セル", &render_mix(&song, 0.0, 4.0), &render_mix(&bounced, 0.0, 4.0));
        let placed = &bounced.tracks[1];
        assert!(placed.clips.is_empty(), "アレンジには置かない");
        assert_eq!(placed.session_clips.iter().map(|c| c.scene_id).collect::<Vec<_>>(), vec![scene_id]);
        assert!(bounced.clip_by_key(source).expect("元のセル").muted);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 元トラックは mute せず焼いたクリップだけを mute するので、そのトラックを通るほかの音 (group の子 / 受けた send /
    /// 同じトラックの別のクリップ) は Bounce の後も鳴り続け、mix は元と同じ (元トラックを mute するとこれらが消える)。
    #[test]
    fn bounce_with_fx_keeps_what_else_flows_through_the_track() {
        use common::model::{Clip, SendMode, Track};
        type Arrange = fn(&mut Song, u32, common::model::ContentId);
        fn add_track(song: &mut Song, content_id: common::model::ContentId, parent: Option<u32>) -> u32 {
            let id = song.alloc_track_id();
            song.tracks.push(Track { id, parent_group_id: parent, ..Track::default() });
            song.place_clip(id, Clip { start_beat: 0.0, length_beats: 4.0, content_id, ..Clip::default() });
            id
        }
        let cases: [(&str, Arrange); 3] = [
            ("group の子を持つ group トラック", |song, tid, content| {
                add_track(song, content, Some(tid));
            }),
            ("send を受けるトラック", |song, tid, content| {
                let from = add_track(song, content, None);
                let t = song.track_by_id_mut(from).expect("send source");
                t.sends.push(common::model::Send { id: 1, dest_track_id: tid, gain: 0.5, mode: SendMode::PostFader, enabled: true });
                t.next_send_id = 2;
            }),
            ("同じトラックに別のクリップ", |song, tid, content| {
                let clip = Clip { start_beat: 3.0, length_beats: 2.0, content_id: content, ..Clip::default() };
                song.place_clip(tid, clip).expect("track");
            }),
        ];
        for (i, (case, arrange)) in cases.into_iter().enumerate() {
            let dir = bounce_temp_dir(&format!("flow_{i}"));
            let (mut song, source) = bounce_source_song(&dir, 0.7, -0.4, false);
            let content = song.clip_by_key(source).expect("source clip").content_id;
            arrange(&mut song, source.track_id, content);
            song.enforce_edit_invariants();
            let bounced = bounce_with_fx(&song, source, &dir);
            assert_same_sound(case, &render_mix(&song, 0.0, 6.0), &render_mix(&bounced, 0.0, 6.0));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn shift_saturates_instead_of_overflowing() {
        let (ws, we, total) =
            shift_window_for_master_latency(u32::MAX, u64::MAX, u64::MAX, u64::MAX);
        assert_eq!((ws, we, total), (u64::MAX, u64::MAX, u64::MAX));
    }

    // ---- docs/plan_unbounded_tracks.md §5: トラック数に上限を置かない ----

    fn peak(capture: &StereoCapture) -> f32 {
        capture.l.iter().chain(&capture.r).fold(0.0f32, |m, v| m.max(v.abs()))
    }

    /// 同じ位置どうしの差の最大。
    fn max_diff(a: &StereoCapture, b: &StereoCapture) -> f32 {
        a.l.iter().chain(&a.r).zip(b.l.iter().chain(&b.r)).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()))
    }

    /// 音源 (2 秒のサイン波 WAV) だけを持つ空の曲と、その音源を鳴らす content。トラックは呼び側が積む。
    fn source_only_song(dir: &std::path::Path) -> (Song, common::model::ContentId) {
        let (mut song, key) = bounce_source_song(dir, 1.0, 0.0, false);
        let content_id = song.clip_by_key(key).expect("source clip").content_id;
        song.tracks.clear();
        (song, content_id)
    }

    /// `n` 本の空トラックを積み、`with_clip` の index のトラックにだけ 0..2 拍のクリップを置く。
    fn push_tracks(song: &mut Song, n: usize, content_id: common::model::ContentId, with_clip: &[usize]) {
        use common::model::{Clip, Track};
        for i in 0..n {
            let id = song.alloc_track_id();
            song.tracks.push(Track { id, ..Track::default() });
            if with_clip.contains(&i) {
                song.place_clip(id, Clip { start_beat: 0.0, length_beats: 2.0, content_id, ..Clip::default() });
            }
        }
    }

    /// `points` (拍, 値) のカーブの automation clip を作る (中身は `song` に登録する)。
    pub(crate) fn curve_clip(
        song: &mut Song,
        id: u32,
        length_beats: f64,
        points: &[(f64, f64)],
    ) -> common::model::AutomationClip {
        use common::model::{AutomationClip, AutomationContent, AutomationPoint, ClipContent};
        let points: Vec<_> = (1u32..)
            .zip(points)
            .map(|(id, &(time_beat, value))| AutomationPoint { id, time_beat, value, ..AutomationPoint::default() })
            .collect();
        let curve = AutomationContent { next_point_id: points.len() as u32 + 1, points };
        let content_id = song.alloc_content(ClipContent::Automation(curve), String::new());
        AutomationClip { id, length_beats, content_id, ..AutomationClip::default() }
    }

    /// 曲頭から `hz` で走る、のこぎり波の LFO。
    pub(crate) fn lfo(id: u32, owner_track_id: u32, hz: f32) -> common::model::ModSource {
        use common::model::{LfoConfig, LfoShape, ModRate, ModRateMode, ModSource, ModSourceKind, RetriggerMode};
        ModSource {
            id,
            owner_track_id,
            color: [0.0; 3],
            kind: ModSourceKind::Lfo(LfoConfig {
                shape: LfoShape::SawUp,
                rate: ModRate { mode: ModRateMode::Free, hz, ..ModRate::default() },
                retrigger: RetriggerMode::FreeRun,
                ..LfoConfig::default()
            }),
            enabled: true,
        }
    }

    /// 旧実装は描画が先頭 32 本までで、33 本目以降のクリップは無音だった (40 本中 33 / 40 本目 = ピーク 0)。
    #[test]
    fn 三十三本目以降のトラックも鳴る() {
        let dir = bounce_temp_dir("unbounded_tracks");
        for k in [32usize, 39] {
            let (mut song, content) = source_only_song(&dir);
            push_tracks(&mut song, 40, content, &[k]);
            song.enforce_edit_invariants();
            let got = peak(&render_mix(&song, 0.0, 2.0));
            assert!(got > 0.3, "{} 本目のクリップが鳴らない: peak {got}", k + 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// solo の「子が solo なら group も透過」は配線の推移閉包で決まる。旧実装は RT で固定長 (32) の BFS を
    /// 回していて、40 段入れ子の group の底で solo したクリップは上の group で黙って mute されていた。
    #[test]
    fn 深く入れ子の_group_の底で_solo_しても鳴る() {
        let dir = bounce_temp_dir("deep_solo");
        let (mut song, content) = source_only_song(&dir);
        push_tracks(&mut song, 40, content, &[39]);
        for i in 1..40 {
            song.tracks[i].parent_group_id = Some(song.tracks[i - 1].id);
        }
        song.tracks[39].solo = true;
        song.enforce_edit_invariants();
        let got = peak(&render_mix(&song, 0.0, 2.0));
        assert!(got > 0.3, "40 段下の solo が上の group で mute された: peak {got}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ランチャーの行の器は曲の行数ぶん届く。旧実装は行群表の容量が 32 + 2 で、33 本目以降のトラックの
    /// セルは撃っても鳴らなかった (アレンジに倒れる)。
    #[test]
    fn 四十本目のトラックのセルを撃つと鳴る() {
        use common::model::{Clip, LaunchSettings, RowPlayback, SessionClip};
        let dir = bounce_temp_dir("unbounded_launcher");
        let (mut song, content) = source_only_song(&dir);
        push_tracks(&mut song, 40, content, &[]);
        let scene_id = song.push_scene();
        let last = song.tracks.last_mut().expect("40 本目");
        let clip_id = last.next_clip_id.max(1);
        last.next_clip_id = clip_id + 1;
        last.session_clips.push(SessionClip {
            scene_id,
            clip: Clip { id: clip_id, start_beat: 0.0, length_beats: 2.0, content_id: content, ..Clip::default() },
            launch: LaunchSettings::default(),
        });
        last.launcher = RowPlayback::Launcher { clip_id };
        song.enforce_edit_invariants();
        let got = peak(&render_mix(&song, 0.0, 2.0));
        assert!(got > 0.3, "40 本目のトラックのセルが鳴らない: peak {got}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 変調ソースの数に上限を置かない。旧実装は 65 個目以降のソースを compile / 値面から落としていたので、
    /// 100 個目の LFO で volume を揺らしても音が変わらなかった。
    #[test]
    fn 百個目の変調ソースも効く() {
        use common::model::{AutomationTarget, ModRouting, Polarity, TrackBuiltinParam};
        let dir = bounce_temp_dir("unbounded_mod");
        let render = |depth: f32| {
            let (mut song, content) = source_only_song(&dir);
            push_tracks(&mut song, 1, content, &[0]);
            let owner = song.tracks[0].id;
            song.mod_sources = (1..=100).map(|id| lfo(id, owner, 3.0)).collect();
            song.tracks[0].mod_routings = vec![ModRouting {
                id: 1,
                source_id: 100,
                target: AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                depth,
                polarity: Polarity::Bipolar,
                enabled: true,
            }];
            song.enforce_edit_invariants();
            render_mix(&song, 0.0, 2.0)
        };
        let (still, moved) = (render(0.0), render(1.0));
        let diff = max_diff(&still, &moved);
        assert!(peak(&still) > 0.3, "前提: 鳴っている");
        assert!(diff > 0.1, "100 個目のソースの変調が音に効いていない: 最大差 {diff}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// worker pool 経路も直列経路と同じ音になる。以前は pool 経路でだけ worker が変調の刻み面を id 表と値から
    /// 組み直していて、id 索引 / 動く深さ (r.md #89 Q9) / buffer 先頭のサンプル位置が落ちていた。
    #[test]
    fn pool_経路でも動く深さの変調が直列と同じ音になる() {
        use common::model::{AutomationTarget, ModRouting, Polarity, TrackBuiltinParam};
        let dir = bounce_temp_dir("pool_moving_depth");
        let (mut song, content) = source_only_song(&dir);
        push_tracks(&mut song, 3, content, &[0, 1, 2]);
        let owner = song.tracks[0].id;
        song.mod_sources = vec![lfo(1, owner, 3.0), lfo(2, owner, 0.7)];
        let routing = |id: u32, source_id: u32, target: AutomationTarget, polarity: Polarity| ModRouting {
            id,
            source_id,
            target,
            depth: 0.8,
            polarity,
            enabled: true,
        };
        let volume = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
        song.tracks[0].mod_routings = vec![
            routing(1, 1, volume, Polarity::Bipolar),
            routing(2, 2, AutomationTarget::ModRoutingDepth { routing_id: 1 }, Polarity::Unipolar),
        ];
        song.enforce_edit_invariants();

        let serial = render_mix(&song, 0.0, 2.0);
        let pooled = render_mix_on(&pooled_engine(3), &song, 0.0, 2.0);
        assert!(peak(&serial) > 0.1, "前提: 鳴っている");
        assert_bit_identical(&serial, &pooled, "pool 経路の音が直列と違う");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 変調のつまみと深さのレーンは、セルに置いてもアレンジに置いても同じに効く (同じカーブなら同じ音)。以前は変調の刻みが
    /// アレンジのクリップしか見ず、撃ったセルのカーブは無視されていた。
    #[test]
    fn 変調のつまみと深さのレーンはセルでも効く() {
        use common::model::{
            AutomationLane, AutomationTarget, LaunchSettings, ModParam, ModRouting, Polarity, RowPlayback,
            SessionAutomationClip, TrackBuiltinParam,
        };
        #[derive(Clone, Copy)]
        enum Place {
            Nowhere,
            Arrangement,
            Cell,
        }
        let dir = bounce_temp_dir("mod_lane_cell");
        // 音量を LFO で揺らし、`target` のレーンに値 `value` の平らなカーブを置く。
        let render = |target: AutomationTarget, value: f64, place: Place| {
            let (mut song, content) = source_only_song(&dir);
            push_tracks(&mut song, 1, content, &[0]);
            song.mod_sources = vec![lfo(1, song.tracks[0].id, 3.0)];
            if matches!(target, AutomationTarget::ModSourceParam { param: ModParam::RateDiv, .. }) {
                song.mod_sources[0].kind.rate_mut().expect("LFO").mode = common::model::ModRateMode::Sync;
            }
            song.tracks[0].mod_routings = vec![ModRouting {
                id: 1,
                source_id: 1,
                target: AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                depth: 0.2,
                polarity: Polarity::Bipolar,
                enabled: true,
            }];
            let clip = curve_clip(&mut song, 1, 2.0, &[(0.0, value)]);
            // 既定値は、つまみの値 (3 Hz / 深さ 0.2) とも `value` とも違う値にしておく。
            let mut lane = AutomationLane::new(target, 0.0);
            match place {
                Place::Nowhere => {}
                Place::Arrangement => lane.clips.push(clip),
                Place::Cell => {
                    lane.put_session_clip(SessionAutomationClip { scene_id: song.push_scene(), clip, launch: LaunchSettings::default() });
                    lane.launcher = RowPlayback::Launcher { clip_id: 1 };
                }
            }
            song.push_lane(song.tracks[0].id, lane);
            song.enforce_edit_invariants();
            render_mix(&song, 0.0, 2.0)
        };
        for (target, value) in [
            (AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate }, 11.0),
            (AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::RateDiv }, 1.0),
            (AutomationTarget::ModRoutingDepth { routing_id: 1 }, 0.9),
        ] {
            let arranged = render(target.clone(), value, Place::Arrangement);
            let cell = render(target.clone(), value, Place::Cell);
            let nowhere = render(target.clone(), value, Place::Nowhere);
            let effect = max_diff(&arranged, &nowhere);
            assert!(effect > 0.05, "前提: {target:?} のレーンが音に効いている (最大差 {effect})");
            assert_bit_identical(&arranged, &cell, &format!("{target:?} のセルの音がアレンジと違う"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 範囲の書き出しの余韻でも、レーンは曲のカーブのまま。行を黙らせる所がオートメーションの行まで落としていて、余韻だけ
    /// つまみの値 (別の音量・別の深さ) で書き出されていた。
    #[test]
    fn 余韻でもレーンの値はつまみへ跳ばない() {
        use common::model::{
            AutomationLane, AutomationTarget, Device, LaunchSettings, ModRouting, NativeDevice, NativeKind, Polarity,
            RowPlayback, SessionAutomationClip, TrackBuiltinParam,
        };
        let dir = bounce_temp_dir("tail_lanes");
        // リバーブの余韻が残る曲の頭 2 拍を、余韻まで書く。
        let render = |edit: &dyn Fn(&mut Song)| {
            let (mut song, content) = source_only_song(&dir);
            push_tracks(&mut song, 1, content, &[0]);
            song.tracks[0].devices.push(Device::Native(NativeDevice::new_added(NativeKind::Reverb, 9001, 2)));
            edit(&mut song);
            song.enforce_edit_invariants();
            let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
            render_span(&EngineShared::new(), &project, &song, RenderSpan::RangeCold { start_beat: 0.0, end_beat: 2.0 }, true)
        };
        let body = common::automation::beats_to_samples(&Song::default(), BOUNCE_SR, 2.0) as usize;
        let volume = || AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
        // つまみは 1.0、余韻の先まで続くカーブが `value`。
        let lane = |song: &mut Song, target: AutomationTarget, value: f64, cell: bool| {
            let clip = curve_clip(song, 1, 64.0, &[(0.0, value)]);
            let mut lane = AutomationLane::new(target, 1.0);
            if cell {
                lane.put_session_clip(SessionAutomationClip { scene_id: song.push_scene(), clip, launch: LaunchSettings::default() });
                lane.launcher = RowPlayback::Launcher { clip_id: 1 };
            } else {
                lane.clips.push(clip);
            }
            song.push_lane(song.tracks[0].id, lane);
        };
        let tremolo = |song: &mut Song| {
            song.mod_sources = vec![lfo(1, song.tracks[0].id, 5.0)];
            song.tracks[0].mod_routings =
                vec![ModRouting { id: 1, source_id: 1, target: volume(), depth: 1.0, polarity: Polarity::Bipolar, enabled: true }];
        };
        let quiet = render(&|song| song.tracks[0].volume = 0.25);
        let still = render(&|_| {});
        assert!(quiet.l.len() > body && max_diff(&quiet, &still) > 0.1, "前提: 余韻まで書いていて、音量が効いている");
        for cell in [false, true] {
            let place = if cell { "セル" } else { "アレンジ" };
            assert_bit_identical(&quiet, &render(&|song| lane(song, volume(), 0.25, cell)), &format!("音量のレーン ({place})"));
            let depth = render(&|song| {
                tremolo(song);
                lane(song, AutomationTarget::ModRoutingDepth { routing_id: 1 }, 0.0, cell);
            });
            assert_bit_identical(&still, &depth, &format!("変調の深さのレーン ({place})"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// pool 経路で描き切った buffer も master の段 (master 音量) を通る — stall の窓の早期 return (`PoolRun::InFlight`)
    /// が、描き切った buffer を素通しにしない。
    #[test]
    fn pool_経路でも_master_音量が効く() {
        let dir = bounce_temp_dir("pool_master_gain");
        let (mut song, content) = source_only_song(&dir);
        push_tracks(&mut song, 3, content, &[0, 1, 2]);
        song.enforce_edit_invariants();
        let engine = pooled_engine(3);
        let unity = render_mix_on(&engine, &song, 0.0, 2.0);
        let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
        project.master_gain.store(0.5f32.to_bits(), Ordering::Relaxed);
        let half = render_mix_in(&engine, &project, &song, 0.0, 2.0);
        assert!(peak(&unity) > 0.1, "前提: 鳴っている");
        assert!(peak(&half) < peak(&unity) * 0.75, "master 音量が pool 経路の出力に効いていない");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 書き出しは buffer ごとに rig と plugin の表を読み直す (書き出しの途中の plugin host の立て直しで差し替わる)。
    /// 途中で差し替えた rig は、次の buffer の描画から使う。
    #[test]
    fn 書き出しの途中で差し替えた_rig_は次の_buffer_から使う() {
        let dir = bounce_temp_dir("rig_swap");
        let rig = |tag: &str| {
            Arc::new(WorkerRig::new(
                None,
                Vec::new(),
                1,
                common::worker_bridge::WorkerBridgeHandle::create(&format!("daw01_test_rig_swap_{tag}_{}", std::process::id()))
                    .expect("worker bridge"),
            ))
        };
        let (first, second) = (rig("first"), rig("second"));
        let engine = Arc::new(EngineShared::new());
        engine.worker.store(Some(Arc::clone(&first)));
        let project = Arc::new(ProjectShared::new(common::protocol::ProjectKey(1), 0));
        let mut buffers = 0;
        let mut on_second_after_swap = None;
        run_export(
            dir.join("swap.wav"),
            Arc::clone(&engine),
            project,
            Song::default(),
            BOUNCE_SR,
            common::process_data::MAX_FRAMES,
            RenderSpan::RangeCold { start_beat: 0.0, end_beat: 4.0 },
            RenderScope::Mix,
            WavExportKind::Audio,
            |_, _, _| {
                buffers += 1;
                match buffers {
                    1 => engine.worker.store(Some(Arc::clone(&second))),
                    2 => on_second_after_swap = Some(second.profile.take().buffers),
                    _ => {}
                }
            },
        )
        .expect("export");
        assert!(buffers > 2, "前提: 何 buffer か描いた");
        assert_eq!(on_second_after_swap, Some(1), "差し替えた rig を次の buffer の描画で使わない (buffer ごとに読み直さない)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `sync_slots` 本の runner (callback 役 1 + worker `sync_slots - 1`) の worker pool を持つ engine
    /// (plugin host は居ないので slot は空)。
    fn pooled_engine(sync_slots: u32) -> EngineShared {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let engine = EngineShared::new();
        engine.worker.store(Some(Arc::new(crate::engine_shared::WorkerRig::new(
            Some(crate::audio_worker::AudioWorkerPool::new(sync_slots).expect("pool")),
            Vec::new(),
            sync_slots as usize,
            common::worker_bridge::WorkerBridgeHandle::create(&format!("daw01_test_wb_{}_{seq}", std::process::id()))
                .expect("worker bridge"),
        ))));
        engine
    }

    fn assert_bit_identical(want: &StereoCapture, got: &StereoCapture, what: &str) {
        let first_diff =
            want.l.iter().chain(&want.r).zip(got.l.iter().chain(&got.r)).position(|(a, b)| a.to_bits() != b.to_bits());
        assert_eq!((want.l.len(), first_diff), (got.l.len(), None), "{what}");
    }

    /// 入れ子の group と return の chain、post / pre fader の send、内蔵 Comp のサイドチェイン、PDC の遅延、envelope
    /// follower を含む曲と、device の報告 latency。
    pub(crate) fn busy_song(dir: &std::path::Path) -> (Song, crate::graph::DeviceLatencies) {
        use common::model::{
            AudioTap, AuxInputRoute, Device, FollowerConfig, ModSource, ModSourceKind, NativeDevice, NativeKind,
            PluginInstance, Send, SendMode,
        };
        let (mut song, content) = source_only_song(dir);
        push_tracks(&mut song, 8, content, &[0, 1, 2, 3, 5]);
        let ids: Vec<u32> = song.tracks.iter().map(|t| t.id).collect();
        let comp = |id: u64, tap: AudioTap| {
            Device::Native(NativeDevice { aux_input: Some(AuxInputRoute { tap }), ..NativeDevice::new_added(NativeKind::Comp, id, 2) })
        };
        // G2 (6) ⊃ { G1 (4) ⊃ { 0, 1 }, 2 }。G1 の Comp は 2 の PostFader で検出する (bus で受ける鍵)。
        song.tracks[0].parent_group_id = Some(ids[4]);
        song.tracks[1].parent_group_id = Some(ids[4]);
        song.tracks[4].parent_group_id = Some(ids[6]);
        song.tracks[2].parent_group_id = Some(ids[6]);
        song.tracks[4].devices.push(comp(9001, AudioTap::post_fader(ids[2])));
        // 3 は G1 の PostFader で検出し (leaf で受ける鍵)、return R (7) へ post / pre fader で送る。5 も R へ。
        song.tracks[3].devices.push(comp(9002, AudioTap::post_fader(ids[4])));
        let send = |id: u32, gain: f32, mode: SendMode| Send { id, dest_track_id: ids[7], gain, mode, enabled: true };
        song.tracks[3].sends = vec![send(1, 0.7, SendMode::PostFader), send(2, 0.4, SendMode::PreFader)];
        song.tracks[5].sends = vec![send(1, 0.5, SendMode::PostFader)];
        song.tracks[7].devices.push(Device::Native(NativeDevice::new_added(NativeKind::Eq, 9003, 2)));
        // 1 に latency を報告する plugin を置き、G1 の合流に PDC を掛ける (plugin host が居ないので処理はされない)。
        song.tracks[1].devices.push(Device::Plugin(PluginInstance {
            id: 9004,
            ..PluginInstance::with_ports(
                "test.latent".into(),
                common::plugin_format::PluginFormat::Clap,
                common::port_config::PortConfig {
                    has_note_input: false,
                    has_note_output: false,
                    has_audio_output: true,
                    has_audio_input: true,
                    has_video_input: false,
                    has_video_output: false,
                },
            )
        }));
        song.mod_sources = vec![ModSource {
            id: 1,
            owner_track_id: ids[7],
            color: [0.0; 3],
            kind: ModSourceKind::EnvelopeFollower { tap: Some(AudioTap::post_fader(ids[7])), follower: FollowerConfig::default() },
            enabled: true,
        }];
        song.enforce_edit_invariants();
        let mut latencies = crate::graph::DeviceLatencies::new();
        latencies.report(9004, 300, false);
        (song, latencies)
    }

    /// 1 buffer の処理を依存グラフで worker pool に流しても直列と bit 一致する (`docs/plan_parallel_graph.md`)。
    /// 入れ子の group と return の chain、post / pre fader の send、内蔵 Comp のサイドチェイン (bus で受ける鍵と leaf で受ける鍵)、
    /// PDC の遅延、envelope follower を含む曲を、runner の数を変えて何度流しても同じ音になる。
    #[test]
    fn bus_を含む曲を_pool_で並列に流しても直列と_bit_一致する() {
        let dir = bounce_temp_dir("pool_busy_graph");
        let (song, latencies) = busy_song(&dir);
        let loading = crate::graph::LoadingDevices::new();
        let sched = compile_schedule(&song, &latencies, &loading, BOUNCE_SR, RenderScope::Mix).expect("compile");
        let has = |pred: fn(&crate::graph::NodeOp) -> bool| sched.nodes.iter().any(pred);
        use crate::graph::NodeOp as Op;
        assert!(has(|op| matches!(op, Op::MixSend { delay: Some(_), .. })), "前提: PDC");
        assert!(has(|op| matches!(op, Op::Key { .. })), "前提: サイドチェイン");
        assert!(has(|op| matches!(op, Op::MixSend { .. })), "前提: send");
        assert!(has(|op| matches!(op, Op::EnvelopeFollow { .. })), "前提: follower");
        assert!(sched.nodes.iter().filter(|op| matches!(op, Op::ProcessGroupFx { .. })).count() >= 3, "前提: bus 3 本");

        let serial = render_mix_with(&EngineShared::new(), &latencies, &song, 0.0, 4.0);
        assert!(peak(&serial) > 0.1, "前提: 鳴っている");
        for sync_slots in [2, 5, 9] {
            let engine = pooled_engine(sync_slots);
            for round in 0..3 {
                let pooled = render_mix_with(&engine, &latencies, &song, 0.0, 4.0);
                assert_bit_identical(&serial, &pooled, &format!("runner {sync_slots} 本の {round} 回目が直列と違う"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r.md #131: host への読み込みが確定していない plugin を持つトラックは **鳴らない** (FX の掛かっていない音を
    /// 出さない)。group の plugin の読み込みは子も待たせ、子の plugin の読み込みはその子だけを待たせる。読み込みが
    /// 確定して表から外れると鳴る — 失敗 (host に登録が無いまま) なら従来どおりその device は素通し。
    #[test]
    fn 読み込み中の_plugin_を持つトラックは鳴らず_確定すると鳴る() {
        use common::model::{Clip, Device, PluginInstance, Track};
        let dir = bounce_temp_dir("loading_devices");
        let (mut song, content) = source_only_song(&dir);
        let fx = |id: u64| {
            Device::Plugin(PluginInstance {
                id,
                ..PluginInstance::with_ports(
                    format!("test.fx{id}"),
                    common::plugin_format::PluginFormat::Clap,
                    common::port_config::PortConfig { has_audio_input: true, has_audio_output: true, ..Default::default() },
                )
            })
        };
        // group (FX 910) の子 2 本: 子 1 は FX 920 を持ち、子 2 は plugin を持たない。どちらも同じクリップ。
        let group = Track { id: song.alloc_track_id(), devices: vec![fx(910)], ..Track::default() };
        let group_id = group.id;
        song.tracks.push(group);
        for devices in [vec![fx(920)], Vec::new()] {
            let id = song.alloc_track_id();
            song.tracks.push(Track { id, parent_group_id: Some(group_id), devices, ..Track::default() });
            song.place_clip(id, Clip { start_beat: 0.0, length_beats: 2.0, content_id: content, ..Clip::default() });
        }
        song.enforce_edit_invariants();
        let render = |loading: &[u64]| {
            let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
            project.loading_devices.store(Arc::new(loading.iter().copied().collect()));
            peak(&render_mix_in(&EngineShared::new(), &project, &song, 0.0, 2.0))
        };
        let (settled, child_loading, group_loading) = (render(&[]), render(&[920]), render(&[910]));
        assert!(child_loading > 0.3, "plugin を持たない子は子 1 の読み込みを待たない: peak {child_loading}");
        assert!(settled > child_loading * 1.5, "確定すると子 1 も (登録の無い FX は素通しで) 鳴る: {settled} / {child_loading}");
        assert_eq!(group_loading, 0.0, "group の plugin が読み込み中なら子も鳴らない");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
