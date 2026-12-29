//! 処理の並びに居ない plugin (バイパス中など) へ、窓での編集を届ける。
//!
//! 画面側の値と発音側の値を分けて持ち、`process()` の中で移す plugin がある (VST3 の controller と processor、LSP の CLAP)。
//! `process()` が来ないと、設定の保存には編集の前の値が入り、つまみの操作も daw_gui に伝わらない。編集を待たせたまま処理が
//! 来ないと分かったら、worker から外した状態で plugin-main が 1 回だけ処理させる。音は捨て、param の event は普段と同じ
//! ように daw_gui へ送る。

use std::time::{Duration, Instant};

use common::protocol::DeviceAddr;

use crate::audio_thread::as_audio_thread;
use crate::plugin_instance::TransportContext;
use crate::{PluginHost, process_server};

/// 編集を待たせたまま処理が来ない時間が、これを超えたら「並びに居ない」とみなす (下限)。
const STALLED_AFTER: Duration = Duration::from_millis(100);

/// [`PluginHost::flush_edits`] が続けて処理させる回数の上限。
const MAX_ROUNDS: usize = 32;

/// 編集を待たせている plugin を見張る印。
pub(crate) struct Waiting {
    /// 見始めたときの、処理した block の数 (`AudioHalf::blocks`)。
    blocks: u64,
    since: Instant,
    /// `process()` から抜けないので手を出せなかった (処理が進むまで、もう試さない)。
    stuck: bool,
}

impl PluginHost {
    /// 編集を待たせている plugin が居るか。
    pub(crate) fn has_unprocessed_edits(&self) -> bool {
        self.instances.values().any(|rec| rec.plugin.unprocessed_edits().is_some())
    }

    /// 処理の並びに居ないと分かった plugin へ、溜まった編集を届ける (周期の仕事)。
    pub(crate) fn flush_stalled_edits(&mut self) {
        let devices: Vec<DeviceAddr> = self.instances.keys().copied().collect();
        for device in devices {
            if self.edits_stalled(device) {
                self.flush_edits(device);
            }
        }
    }

    /// `wanted` の plugin へ、いま溜まっている編集を届け終える (設定を取り出す直前)。鳴っている plugin は次の block で受け取る
    /// ので、それを待つ。
    pub(crate) fn settle_edits(&mut self, wanted: impl Fn(DeviceAddr) -> bool) {
        let mut waiting: Vec<(DeviceAddr, u64)> = Vec::new();
        for (&device, rec) in self.instances.iter().filter(|(d, _)| wanted(**d)) {
            if rec.plugin.unprocessed_edits().is_some() {
                waiting.push((device, rec.plugin.audio_half().blocks()));
            }
        }
        let deadline = Instant::now() + self.stalled_after();
        loop {
            // 1 block 処理したら、それより前の編集は受け取っている (その後に来た編集は、次に取り出すときの分)。
            waiting.retain(|&(device, blocks)| {
                self.instances
                    .get(&device)
                    .is_some_and(|rec| rec.plugin.unprocessed_edits().is_some() && rec.plugin.audio_half().blocks() == blocks)
            });
            if waiting.is_empty() || Instant::now() >= deadline || waiting.iter().all(|&(d, _)| self.edits_stalled(d)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        for (device, _) in waiting {
            self.flush_edits(device);
        }
    }

    /// 鳴っている plugin には、この間に必ず block が来る。
    fn stalled_after(&self) -> Duration {
        let block = f64::from(self.session.max_frames) / f64::from(self.session.sample_rate.max(1));
        STALLED_AFTER.max(Duration::from_secs_f64(2.0 * block))
    }

    /// `device` が編集を待たせたまま、処理が来ていないか。
    fn edits_stalled(&mut self, device: DeviceAddr) -> bool {
        let stalled_after = self.stalled_after();
        let Some(rec) = self.instances.get_mut(&device) else { return false };
        if rec.plugin.unprocessed_edits().is_none() {
            rec.waiting = None;
            return false;
        }
        let blocks = rec.plugin.audio_half().blocks();
        match &rec.waiting {
            Some(w) if w.blocks == blocks => !w.stuck && w.since.elapsed() >= stalled_after,
            _ => {
                rec.waiting = Some(Waiting { blocks, since: Instant::now(), stuck: false });
                false
            }
        }
    }

    fn flush_edits(&mut self, device: DeviceAddr) {
        if self.instances.get(&device).and_then(|rec| rec.waiting.as_ref()).is_some_and(|w| w.stuck) {
            return;
        }
        let entry = match self.detach_and_quiesce(device) {
            Ok(Some(entry)) => entry,
            // 初期化に失敗して外れたまま。
            Ok(None) => return,
            Err(()) => {
                if let Some(rec) = self.instances.get_mut(&device) {
                    let blocks = rec.plugin.audio_half().blocks();
                    rec.waiting = Some(Waiting { blocks, since: Instant::now(), stuck: true });
                }
                return;
            }
        };
        if let Some(rec) = self.instances.get_mut(&device) {
            rec.waiting = None;
            // SAFETY: `ProcessData` は record の shmem が生きている間有効。読むだけ。
            let transport = TransportContext::from_process_data(unsafe { &*rec.shmem.ptr() }, rec.plugin.has_ara_session());
            let transport = TransportContext { is_playing: false, ..transport };
            let half = rec.plugin.audio_half();
            // SAFETY: 上で registry から外し、quiesce で worker が抜けている。
            let audio = unsafe { half.get() };
            let mut events = Vec::new();
            // region の無い ARA の plugin にも、この間だけは呼んで渡す。
            let ara_idle = audio.ara_idle();
            audio.set_ara_idle(false);
            // 1 回に載らない分は次の回で渡る。頼み続ける plugin のために回数は切る。
            for _ in 0..MAX_ROUNDS {
                let Some(frames) = rec.plugin.unprocessed_edits() else { break };
                let silence = vec![0.0; frames as usize];
                if let Err(e) = as_audio_thread(|| audio.process(frames, &[], &[], &[&silence, &silence], &[], &transport)) {
                    tracing::warn!(error = ?e, ?device, "処理の並びに居ない plugin へ編集を届けられない");
                    break;
                }
                audio.drain_out_notes_into(&mut Vec::new());
                events.append(&mut process_server::take_param_events(audio, device));
            }
            audio.set_ara_idle(ara_idle);
            events.into_iter().for_each(|e| self.emit(e));
        }
        self.republish(device, entry);
    }
}
