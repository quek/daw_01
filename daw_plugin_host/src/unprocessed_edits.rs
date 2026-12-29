//! 処理の並びに居ない plugin (バイパス中など) へ、窓での編集を届ける。
//!
//! 画面側の値と発音側の値を分けて持ち、`process()` の中で移す plugin がある (VST3 の controller と processor、LSP の CLAP)。
//! `process()` が来ないと、設定の保存には編集の前の値が入り、つまみの操作も daw_gui に伝わらない。編集を待たせたまま処理が
//! 来ないと分かったら、worker から外した状態で plugin-main が 1 回だけ処理させる。音は捨て、param の event は普段と同じ
//! ように daw_gui へ送る。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use common::protocol::{DeviceAddr, PluginEvent, ProjectKey, WindowEdits};

use crate::audio_thread::as_audio_thread;
use crate::plugin_instance::TransportContext;
use crate::{PluginHost, process_server};

/// 編集を待たせたまま処理が来ない時間が、これを超えたら「並びに居ない」とみなす (下限)。
const STALLED_AFTER: Duration = Duration::from_millis(100);

/// 書き出しの間に保存が重なったとき、書き出しの側の次の block を待つ上限。
const RENDER_WAIT: Duration = Duration::from_secs(1);

/// 設定を取り出す前に、編集の頼んだ別スレッドの仕事 (ファイルの読み込みなど) を待つ上限。
const WORKER_WAIT: Duration = Duration::from_secs(2);

/// [`PluginHost::flush_edits`] が続けて処理させる回数の上限 (plugin が [`LoadedPlugin::blocks_to_take_edits`] でもっと要ると
/// 言えば、その回数)。
///
/// [`LoadedPlugin::blocks_to_take_edits`]: crate::plugin_instance::LoadedPlugin::blocks_to_take_edits
const MAX_ROUNDS: u64 = 32;

/// 編集を待たせている plugin を見張る印。
pub(crate) struct Waiting {
    /// 見始めたときの、処理した block の数 (`AudioHalf::blocks`)。
    blocks: u64,
    since: Instant,
    /// `process()` から抜けないので手を出せなかった (処理が進むまで、もう試さない)。
    stuck: bool,
}

/// [`PluginHost::settle_edits`] が、編集を受け取り終えるのを待っている plugin。`blocks` は `AudioHalf::blocks` の数え方。
struct Settling {
    device: DeviceAddr,
    /// 編集を受け取った block ([`block_taking_edits`])。
    taking: Option<u64>,
    /// 頼み続ける plugin でも、ここまで数えられたら見始める前の編集は受け取っている。
    enough: u64,
    /// 最後に見た数と、それに変わった時刻。
    blocks: u64,
    moved: Instant,
    /// 別スレッドの仕事を待っている (`LoadedPlugin::edits_wait_for_worker`)。
    worker: bool,
}

/// 編集は `process()` の頭で受け取られる。残っていないと分かった後も、受け取ったかもしれない block がまだ処理の途中なら、
/// その数え (`AudioHalf::blocks`) を返す。`before` = 前に見たときの答え。`pending` は `blocks` より先に読む (逆だと、残って
/// いるのを見る前に終わった block を、受け取った block と取り違える)。
pub(crate) fn block_taking_edits(pending: bool, blocks: u64, before: Option<u64>) -> Option<u64> {
    let processing = blocks % 2 == 1;
    (!pending && processing && before.is_none_or(|seen| seen == blocks)).then_some(blocks)
}

impl PluginHost {
    /// 編集を待たせている plugin が居るか。
    pub(crate) fn has_unprocessed_edits(&self) -> bool {
        self.instances.values().any(|rec| rec.plugin.unprocessed_edits().is_some())
    }

    /// 処理の並びに居ないと分かった plugin へ、溜まった編集を届ける (周期の仕事)。
    ///
    /// 書き出しの間は手を出さない: 描く側が途中で待つことがあり (動画の絵を待つなど)、来ない block と見分けられない。割り込んだ
    /// 1 回は書き出す音に残る。
    pub(crate) fn flush_stalled_edits(&mut self) {
        if self.rendering {
            return;
        }
        let devices: Vec<DeviceAddr> = self.instances.keys().copied().collect();
        for device in devices {
            if self.edits_stalled(device) {
                let (events, _) = self.flush_edits(device, Instant::now());
                events.into_iter().for_each(|e| self.emit(e));
            }
        }
    }

    /// `project` の plugin へ、いま溜まっている編集を届け終える (設定を取り出す直前)。鳴っている plugin は続く block で受け取る
    /// ので、それを待つ。返すのは、普段の報告と違う扱いになった device。
    pub(crate) fn settle_edits(&mut self, project: ProjectKey) -> HashMap<DeviceAddr, WindowEdits> {
        let stalled_after = if self.rendering { RENDER_WAIT } else { self.stalled_after() };
        let deadline = Instant::now() + WORKER_WAIT;
        let mut waiting: Vec<Settling> = Vec::new();
        for (&device, rec) in self.instances.iter().filter(|(d, _)| d.project == project) {
            if rec.plugin.unprocessed_edits().is_some() {
                let blocks = rec.plugin.audio_half().blocks();
                // 1 block を、始めと終わりで 2 つ数える。
                let enough = blocks + 2 * rec.plugin.blocks_to_take_edits();
                waiting.push(Settling { device, enough, taking: None, blocks, moved: Instant::now(), worker: false });
            }
        }
        loop {
            waiting.retain_mut(|s| {
                let Some(rec) = self.instances.get(&s.device) else { return false };
                let pending = rec.plugin.unprocessed_edits().is_some();
                s.worker = rec.plugin.edits_wait_for_worker();
                let blocks = rec.plugin.audio_half().blocks();
                if blocks != s.blocks {
                    (s.blocks, s.moved) = (blocks, Instant::now());
                }
                s.taking = block_taking_edits(pending, blocks, s.taking);
                (pending || s.taking.is_some()) && (s.worker || blocks < s.enough)
            });
            let given_up = |s: &Settling| s.worker && Instant::now() >= deadline;
            let stalled = |s: &Settling| s.moved.elapsed() >= stalled_after;
            if waiting.iter().all(|s| given_up(s) || stalled(s) || !self.rendering && self.edits_stalled(s.device)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut out = HashMap::new();
        for s in waiting {
            let playing = s.worker && s.moved.elapsed() < stalled_after;
            let (events, taken) =
                if self.rendering || playing { (Vec::new(), false) } else { self.flush_edits(s.device, deadline) };
            let (edited, events): (Vec<_>, Vec<_>) = events.into_iter().partition(|e| matches!(e, PluginEvent::PluginStateChanged { .. }));
            events.into_iter().for_each(|e| self.emit(e));
            if !taken {
                tracing::warn!(device = ?s.device, "窓での編集を、設定に入れられない");
                out.insert(s.device, WindowEdits::Left);
            } else if !edited.is_empty() {
                out.insert(s.device, WindowEdits::Taken);
            }
        }
        out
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

    /// worker から外して処理させ、溜まった編集を届ける。別スレッドの仕事が終わるのは `deadline` まで待つ。返すのは、その間に
    /// plugin が出した event と、届け終えたか。
    pub(crate) fn flush_edits(&mut self, device: DeviceAddr, deadline: Instant) -> (Vec<PluginEvent>, bool) {
        let _call = crate::main_watch::calling(Some(device));
        let mut events = Vec::new();
        if self.instances.get(&device).and_then(|rec| rec.waiting.as_ref()).is_some_and(|w| w.stuck) {
            return (events, false);
        }
        let entry = match self.detach_and_quiesce(device) {
            Ok(Some(entry)) => entry,
            // 初期化に失敗して外れたまま。
            Ok(None) => return (events, true),
            Err(()) => {
                if let Some(rec) = self.instances.get_mut(&device) {
                    let blocks = rec.plugin.audio_half().blocks();
                    rec.waiting = Some(Waiting { blocks, since: Instant::now(), stuck: true });
                }
                return (events, false);
            }
        };
        let mut taken = true;
        if let Some(rec) = self.instances.get_mut(&device) {
            rec.waiting = None;
            // SAFETY: `ProcessData` は record の shmem が生きている間有効。読むだけ。
            let transport = TransportContext::from_process_data(unsafe { &*rec.shmem.ptr() }, rec.plugin.has_ara_session());
            let transport = TransportContext { is_playing: false, ..transport };
            let half = rec.plugin.audio_half();
            // SAFETY: 上で registry から外し、quiesce で worker が抜けている。
            let audio = unsafe { half.get() };
            // region の無い ARA の plugin にも、この間だけは呼んで渡す。
            let ara_idle = audio.ara_idle();
            audio.set_ara_idle(false);
            // 1 回に載らない分は次の回で渡る。頼み続ける plugin のために回数は切る。
            let mut rounds = rec.plugin.blocks_to_take_edits().max(MAX_ROUNDS);
            while let Some(frames) = rec.plugin.unprocessed_edits() {
                let silence = vec![0.0; frames as usize];
                if let Err(e) = as_audio_thread(|| audio.process(frames, &[], &[], &[&silence, &silence], &[], &transport)) {
                    tracing::warn!(error = ?e, ?device, "処理の並びに居ない plugin へ編集を届けられない");
                    taken = false;
                    break;
                }
                audio.drain_out_notes_into(&mut Vec::new());
                events.append(&mut process_server::take_param_events(audio, device));
                if rec.plugin.edits_wait_for_worker() {
                    if Instant::now() >= deadline {
                        taken = false;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                rounds -= 1;
                if rounds == 0 {
                    break;
                }
            }
            audio.set_ara_idle(ara_idle);
            rec.restarts.edits_delivered();
        }
        self.republish(device, entry);
        (events, taken)
    }
}
