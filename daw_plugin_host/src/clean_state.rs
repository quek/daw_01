//! plugin を音の残っていない状態へ戻す (書き出し / 焼き込みの前とパニック)。

use anyhow::Result;

use crate::audio_thread::as_audio_thread;
use crate::plugin_instance::{AudioProcessorHalf, LoadedPlugin, NoteTransition, TimedNoteEvent, TransportContext};

/// これより小さければ鳴り止んだとみなす (-120 dB)。
const SILENT: f32 = 1e-6;
/// 鳴り止んだとみなす無音の長さ (秒)。ディレイの繰り返しや、止まって聞こえる LFO の谷より長く取る。
const DECAYED_SECS: f64 = 1.0;
/// 全 plugin が鳴り止むのを待つ上限の合計 (実時間)。パニックの間 engine が出力を閉じておく上限 (2 秒) より短く。
/// 長い残響やドローンは打ち切り、その後の初期化に任せる。
pub(crate) const RING_OUT_BUDGET: std::time::Duration = std::time::Duration::from_millis(1_500);

/// `plugin` を初期化する。deactivate → activate は押さえたままの声 (VCV Rack 2)、`reset()` は CLAP の余韻を消す。
/// どちらでも声や余韻が消えない plugin (Surge XT) があるので、その前に `limit` まで空回しして鳴り止ませる。
///
/// `Err` = activate できなかった (inactive のまま)。
///
/// # Safety
///
/// quiesced window の中 (registry から外し、worker が抜けた後) で plugin-main thread から呼ぶ。
pub(crate) unsafe fn restore(
    plugin: &mut dyn LoadedPlugin,
    sample_rate: f64,
    max_frames: u32,
    transport: TransportContext,
    limit: std::time::Duration,
) -> Result<()> {
    let latency_secs = f64::from(plugin.query_latency()) / sample_rate;
    let half = plugin.audio_half();
    // SAFETY: 呼び側の契約 (quiesced window)。
    let audio = unsafe { half.get() };
    as_audio_thread(|| ring_out(audio, sample_rate, max_frames, transport, DECAYED_SECS + latency_secs, limit));
    reactivate(plugin, sample_rate, max_frames)
}

/// `plugin` を activate し直す (いま active でなくてもよい)。設定は残る。`Err` = activate できなかった (音は出せない)。
///
/// plugin-main thread で、worker が触っていないときに呼ぶ。
pub(crate) fn reactivate(plugin: &mut dyn LoadedPlugin, sample_rate: f64, max_frames: u32) -> Result<()> {
    plugin.stop_processing();
    plugin.deactivate();
    plugin.activate(sample_rate, crate::plugin_instance::MIN_BLOCK_FRAMES, max_frames)?;
    plugin.start_processing()?;
    plugin.reset();
    Ok(())
}

/// 全部のノートを離し、無音が `quiet_secs` 続くまで (長くても `limit`) 空回しする。
fn ring_out(
    audio: &mut dyn AudioProcessorHalf,
    sample_rate: f64,
    max_frames: u32,
    transport: TransportContext,
    quiet_secs: f64,
    limit: std::time::Duration,
) {
    let transport = TransportContext { is_playing: false, ..transport };
    // note_id は「どのノートでも」(CLAP / VST3 へは -1 で渡る)。
    let offs = (0..128).map(|key| TimedNoteEvent { time: 0, event: NoteTransition::Off { note_id: u32::MAX, key } });
    let offs: Vec<TimedNoteEvent> = offs.collect();
    let silence = vec![0.0; max_frames as usize];
    let secs = f64::from(max_frames) / sample_rate;
    let deadline = std::time::Instant::now() + limit;
    let mut quiet = 0.0;
    let mut events: &[TimedNoteEvent] = &offs;
    while quiet < quiet_secs && std::time::Instant::now() < deadline {
        if let Err(e) = audio.process(max_frames, events, &[], &[&silence, &silence], &[], &transport) {
            tracing::warn!(error = ?e, "ring out: process failed");
            return;
        }
        events = &[];
        quiet = if output_peak(audio, max_frames as usize) < SILENT { quiet + secs } else { 0.0 };
    }
}

/// 直前の block の、全出力 (パラアウトを含む) のピーク。
fn output_peak(audio: &dyn AudioProcessorHalf, frames: usize) -> f32 {
    let main = (0..2).filter_map(|ch| audio.output_buffer(ch));
    let aux = (0..common::process_data::MAX_AUX_OUT)
        .flat_map(|port| (0..2).filter_map(move |ch| audio.aux_output_buffer(port, ch)));
    main.chain(aux).flat_map(|buf| &buf[..frames.min(buf.len())]).fold(0.0, |m, v| m.max(v.abs()))
}
