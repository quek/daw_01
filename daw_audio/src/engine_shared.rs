//! Audio engine の **共有面** (`engine.rs` から分離、`docs/plan_project_tabs.md` §3):
//! IPC 受信ループ / export thread / notify thread と CPAL コールバックが wait-free に
//! 共有する構造体群。
//!
//! - [`SharedState`] — デバイス全体のフラグ面 (panic / park / app_active) とアイドル park。
//! - [`PluginEntry`] / [`SyncSlot`] / [`WorkerRig`] — plugin dispatch の pair と隔離
//!   (poisoning contract は `common::plugin_ref`)。
//! - [`ProjectShared`] — **プロジェクト (= タブ) ごと**の transport とミラー。
//! - [`EngineShared`] — デバイス全体のミラーと開いている project の一覧。
//!
//! RT 私有側 (`ProjectRt` / `DeviceRt` / `RtBundle`) は `engine.rs`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use arc_swap::{ArcSwap, ArcSwapOption};
use common::model::Song;
use common::plugin_ref::{PluginRef, WorkerSyncRef};
use common::protocol::{InstanceToken, ProjectKey};
use common::worker_bridge::WorkerBridgeHandle;

use crate::audio_clip_renderer::AudioClipRenderer;
use crate::audio_worker::AudioWorkerPool;
use crate::engine::PlaybackCommand;
use crate::sampler::SamplerRig;

/// `pending_seek` の sentinel = 「seek 要求なし」。playhead はサンプル単位で、
/// この値 (u64::MAX サンプル ≈ 数百万年) に達することは現実的に無いので
/// 「要求なし」を表す番兵に使える。
pub const NO_PENDING_SEEK: u64 = u64::MAX;
/// [`ProjectShared::pending_count_in`] の「要求なし」。
pub const NO_PENDING_COUNT_IN: u64 = u64::MAX;

/// デバイス全体の wait-free フラグ面 (IPC 受信ループが書き、audio thread が
/// 毎 buffer 読む)。project ごとの transport は [`ProjectShared`]。
pub struct SharedState {
    /// パニックボタンの declick トリガ。 IPC スレッドが
    /// `AudioCommand::Panic` で `true` を store、 CPAL コールバックが各 buffer 頭で
    /// `swap(false)` して master を fade-out → hold へ入れる。 panic が全 plugin を
    /// mix から外す瞬間の段差クリックを、 master を先にフェードミュートして隠す
    /// ための edge フラグ。デバイス最終ミックス (全 project の合算) に掛かる。
    pub panic_declick: AtomicBool,
    /// declick の hold を解除して fade-in へ移すトリガ。 daw_gui が
    /// `ReinitAllPlugins` の完了 (`PluginsReinitDone`) を確認してから
    /// `AudioCommand::PanicRelease` で `true` を store する。 これで master の
    /// ミュート解除を「固定タイマー」 ではなく「reinit が実際に終わった瞬間」 に
    /// 結びつけ、 GUI メインスレッド stall や巨大 reinit でも、 plugin が mix に
    /// 残ったまま master が戻る (= クリック / reverb tail 復活) ことを防ぐ。
    pub panic_release: AtomicBool,
    /// r.md #49: daw_01 の窓 (メイン / 動画プレビュー / プラグインエディタ) のいずれかが
    /// アクティブか。daw_gui が `AudioCommand::SetAppActive` で更新する。
    ///
    /// **これは park の条件の 1 つでしかない**。park してよいかは engine が決める
    /// (§`idle_park_state`)。起動時は true — daw_gui からの最初の報告が届くまで
    /// 「非アクティブ」と誤認して park しないため。
    pub app_active: AtomicBool,
    /// park 条件が連続して成立しているサンプル数。1 つでも崩れたら 0 に戻る。
    /// CPAL コールバック単独の writer。
    pub idle_silent_samples: AtomicU64,
    /// park すべき状態に達した。CPAL コールバックが立て、デバイスの制御
    /// スレッドが追従する (`crate::device::control`。コールバック内から stream は触れない)。
    pub park_requested: AtomicBool,
    /// 先読み (`crate::engine::pipeline`) をしたいか。daw_gui が `AudioCommand::SetRenderAhead` で書き、
    /// callback が毎回読む。起動時は true (環境設定の既定と同じ)。
    pub render_ahead_wanted: AtomicBool,
    /// r.md #156: 開いているデバイスの入力 / 出力レイテンシ (frames、`AudioDeviceInfo` と同じ値)。デバイスを
    /// 開く側 (`crate::device`) が開いた・開き直したときに書き、callback が毎回読んで `DeviceIo` に載せる。
    pub input_latency_frames: AtomicU32,
    pub output_latency_frames: AtomicU32,
}

/// r.md #49: 無音かつアイドルがこの秒数続いたらコールバックを park する (`crate::device::control`)。
///
/// 「音が消えてから」数えるので、リバーブの残響や自走プラグイン (VCV Rack 等) が
/// 鳴っている間はカウンタが進まず park しない = ブツッと切れる音は構造的に出ない。
pub const IDLE_PARK_DELAY_SECS: u64 = 5;

/// 「無音」とみなす master ピークの閾値 (≈ -120 dBFS)。24bit の LSB より
/// 十分下なので、可聴音を無音と誤判定することはない。
pub const IDLE_SILENCE_PEAK: f32 = 1.0e-6;

/// r.md #49: 今 buffer が park 条件を満たすか。
///
/// CPAL コールバックから atomic の読み値だけで呼ぶ純関数 (RT 安全 — 確保も
/// ロックも I/O もしない)。`playing` は engine の内部状態 = 「走っているか」の
/// 唯一の所有者で、GUI 側はこれを観測している (r.md #51)。複数 project では
/// 「どれか 1 つでも走っている / count-in 中」で呼ぶ。
#[must_use]
pub fn buffer_is_idle(
    app_active: bool,
    playing: bool,
    preroll_remaining: u64,
    export_running: bool,
    peak_l: f32,
    peak_r: f32,
) -> bool {
    !app_active
        && !playing
        && preroll_remaining == 0
        && !export_running
        && peak_l.abs() < IDLE_SILENCE_PEAK
        && peak_r.abs() < IDLE_SILENCE_PEAK
}

/// r.md #51: この buffer の末尾で transport を畳む (停止 or loop wrap) べきか。
///
/// - loop が有効なら loop 終端で wrap する (録音中も同じ — ループ録音は
///   「範囲を繰り返す」意図なので、そこで曲末判定を持ち出さない)。
/// - loop が無効なら曲末で停止する。ただし **`keep_rolling` なら停止しない**。
///
/// `keep_rolling` に含まれるのは 2 つ:
/// - **録音中** — 録音は曲の後ろへ素材を継ぎ足す操作でもあり、最後のクリップの
///   末尾で勝手に止まると曲の続きを録れない (参照 DAW 5 製品とも曲末で録音を
///   止めない)。
/// - **ランチャーが鳴っている / この先鳴り出す** (r.md #87) — セルはアレンジのクリップの外側で
///   自分の時間軸を回すので、「アレンジの曲末」は再生をやめる理由にならない。
///   ここを見落とすと、アレンジが空の曲でセルを撃った瞬間に曲末判定が立ち、
///   **1 小節ほど鳴ってから勝手に停止する** (= ループしないように見える。
///   トランスポートのループを ON にすると曲末判定が使われなくなるので直る、
///   という紛らわしい症状になる)。
#[must_use]
pub fn reached_transport_end(
    keep_rolling: impl FnOnce() -> bool,
    loop_end_reached: Option<bool>,
    song_has_ended: bool,
) -> bool {
    match loop_end_reached {
        Some(reached) => reached,
        None => song_has_ended && !keep_rolling(),
    }
}

/// r.md #49: 連続アイドルサンプル数の更新。アイドルでない buffer が 1 つでも
/// 挟まったら 0 に戻る (= 「連続して」の意味)。加算後の値を返す。
///
/// **`load` → 加算 → `store` ではなく `fetch_add` で行う**。カウンタは
/// コールバック以外 (receive loop の `wake_stream`) も 0 へ落とすので、
/// load と store の間に入った reset を取りこぼすと、**起こした直後に古い
/// カウント値が復活して即座に park し直す** = 再生開始と同時に無音になる。
pub fn advance_idle_counter(counter: &AtomicU64, idle: bool, frames: u64) -> u64 {
    if idle {
        counter
            .fetch_add(frames, Ordering::AcqRel)
            .saturating_add(frames)
    } else {
        counter.store(0, Ordering::Release);
        0
    }
}

impl SharedState {
    pub fn new() -> Self {
        Self {
            panic_declick: AtomicBool::new(false),
            panic_release: AtomicBool::new(false),
            // 起動直後は「アクティブ」から始める。daw_gui の最初の
            // `SetAppActive` が届く前に park してしまうのを防ぐ。
            app_active: AtomicBool::new(true),
            idle_silent_samples: AtomicU64::new(0),
            park_requested: AtomicBool::new(false),
            render_ahead_wanted: AtomicBool::new(true),
            input_latency_frames: AtomicU32::new(0),
            output_latency_frames: AtomicU32::new(0),
        }
    }
}

impl Default for SharedState {
    fn default() -> Self {
        Self::new()
    }
}

/// 1 loaded plugin instance ぶんの daw_audio 側リソース。`plugin_refs`
/// (device_id → entry) の値。map の clone は `Arc` の refcount bump なので、
/// recv loop での snapshot-copy-mutate-publish が安価。
pub struct PluginEntry {
    /// shmem 上の `ProcessData` への参照 (device_id / token 込み)。
    pub plugin_ref: PluginRef,
    /// plan §4: dispatch timeout でこの device を隔離した。以後の buffer は
    /// この device を skip (= bypass) し、**pd (shmem) にも触らない** —
    /// timeout した `process()` は plugin_host 側でまだ走っている可能性が
    /// あり、入力を書くと並行 process と race する。plugin_host respawn /
    /// SetSlotPlugin 再ロード (= 新 entry) で解除。
    pub quarantined: AtomicBool,
    /// 鳴らすはずのブロックを処理しなかった (外れている・失敗した)。書き出しが下ろして見る。
    pub missed: AtomicBool,
    /// 溜めた音があるか (`crate::graph::bypass`)。
    pub life: crate::graph::bypass::LifeCell,
    /// `AudioEvent::PluginUnresponsive` を送ったか (notify thread の dedup)。
    pub unresponsive_notified: AtomicBool,
    /// 応答を待つ長さ (音の中身を見るテストが、偽の plugin host の遅れで落ちないように)。
    #[cfg(test)]
    pub timeout_ms: AtomicU32,
    /// daw_audio 側の shmem mapping を entry の寿命に束ねる (旧 `Box::leak`
    /// の解消 — plan §4)。entry が map から外れ、全 snapshot (RT bundle /
    /// mirror / export guard) が死ぬと off-thread で unmap される。
    /// テストは heap の `ProcessData` を直接指すので `None`。
    pub _handle: Option<common::process_data::ProcessDataHandle>,
}

impl PluginEntry {
    pub fn new(
        device_id: u64,
        token: InstanceToken,
        handle: common::process_data::ProcessDataHandle,
    ) -> Self {
        Self {
            plugin_ref: PluginRef {
                device_id,
                token,
                process_data: handle.ptr(),
            },
            quarantined: AtomicBool::new(false),
            missed: AtomicBool::new(false),
            life: Default::default(),
            unresponsive_notified: AtomicBool::new(false),
            #[cfg(test)]
            timeout_ms: AtomicU32::new(common::plugin_ref::DISPATCH_TIMEOUT_MS),
            _handle: Some(handle),
        }
    }

    /// テスト用: shmem を立てず heap 上の `ProcessData` を指す entry。
    #[cfg(test)]
    pub(crate) fn for_test(
        device_id: u64,
        process_data: *mut common::process_data::ProcessData,
    ) -> Self {
        Self {
            plugin_ref: PluginRef {
                device_id,
                token: InstanceToken(device_id),
                process_data,
            },
            quarantined: AtomicBool::new(false),
            missed: AtomicBool::new(false),
            life: Default::default(),
            unresponsive_notified: AtomicBool::new(false),
            #[cfg(test)]
            timeout_ms: AtomicU32::new(common::plugin_ref::DISPATCH_TIMEOUT_MS),
            _handle: None,
        }
    }
}

/// device_id (安定 `PluginInstance::id`、**その project 内の名前**) → entry。
/// schedule / song 側の `devices[i].id` からこの map を直接引く (positional slot
/// map は v29 で廃止)。project ごとに 1 つ ([`ProjectShared::plugin_refs`])。
pub type PluginRefs = HashMap<u64, Arc<PluginEntry>>;

/// 1 worker handshake pair (audio 側の依頼口 ↔ plugin_host worker i)。
pub struct SyncSlot {
    pub sync: WorkerSyncRef,
    /// plan §4 poisoning contract: dispatch timeout を観測した pair は
    /// dispatch 禁止 (host の worker はまだその `process()` の中に居て、
    /// 次 dispatch が「走行中の process と並行に入力を書く」事故に
    /// なるため)。host がその依頼を終えたら [`WorkerRig::heal`] が下ろす。
    pub poisoned: AtomicBool,
}

/// runner 1 本の plugin の依頼口 ([`WorkerRig::lease`])。
#[derive(Clone, Copy)]
pub struct PairLease<'a> {
    rig: &'a WorkerRig,
    runner: usize,
}

impl<'a> PairLease<'a> {
    /// この手でこの runner が使う pair。手の途中で poison されたら、手の残りの plugin は呼び側の gate が弾く
    /// (借り替えは次の手の頭の [`WorkerRig::lease`] — 1 つの手の中で timeout まで待つのは高々 1 回)。
    /// pool が stall した (流れを見捨てた) 後は `None` — 動き出した生き残りは手の中の残りの plugin を
    /// 叩かない (窓を長引かせず、立て直される host へ捨てる buffer の依頼を送らない。`crate::audio_worker`)。
    pub fn slot(&self) -> Option<&'a SyncSlot> {
        if self.rig.pool.as_ref().is_some_and(AudioWorkerPool::is_stalled) {
            return None;
        }
        let lease = self.rig.leases.get(self.runner)?;
        self.rig.slots.get(lease.load(Ordering::Relaxed) as usize)
    }

    /// この runner が plugin の完了を `ns` 待った、と内訳へ記録し、dispatch を 1 回終えたことを pool の stall の判定の
    /// 進みに数える (`AudioWorkerPool::note_progress` — 期限内の遅い plugin が 1 つの手に積み重なっても、生きた runner
    /// を stall と判定しない)。
    #[inline]
    pub fn record_dispatch_wait(&self, ns: u64) {
        self.rig.profile.add_dispatch(self.runner, ns);
        if let Some(pool) = &self.rig.pool {
            pool.note_progress(self.runner);
        }
    }
}

/// worker pool 一式 (plugin_host との handshake 面 + audio 側 worker threads)。
/// recv loop が `OpenWorkerPool` で off-thread 構築し、[`DeviceBundle`] で RT へ
/// 配送する。旧 rig は recycle ring 経由で off-thread drop — `AudioWorkerPool`
/// の Drop (worker join) が RT を塞がない (plan §4)。デバイス全体で 1 つ
/// (全 project が共有し、project ごとに直列に dispatch する)。
///
/// **フィールド順序が drop 順序**: `pool` (worker threads join — slots の
/// raw pointer を deref し得る) → `slots` → `bridge` (slots の
/// `channel` ptr の backing shmem) の順で落とすこと。
pub struct WorkerRig {
    /// `None` = `AudioWorkerPool::new` 失敗 (serial fallback で runner 0 のみ使用)。
    pub pool: Option<AudioWorkerPool>,
    /// pair の全部 (runner の数 + 予備 `common::worker_bridge::SPARE_PAIRS`)。
    pub slots: Vec<SyncSlot>,
    /// runner ごとに今借りている pair (`slots` の添字)。書き手はその runner だけ ([`Self::lease`])。
    leases: Vec<AtomicU32>,
    /// どの runner も借りていない、使える pair の bit (`slots` の添字)。下ろすのは借りる runner、立てるのは
    /// [`Self::heal`]。
    free_pairs: AtomicU64,
    /// runner が手放した、poison された pair の bit。立てるのは手放した runner、下ろすのは [`Self::heal`]。
    zombie_pairs: AtomicU64,
    /// poison された pair を借りたまま、空きが無くて借り替えられなかった runner がいる。
    degraded: AtomicBool,
    /// shmem mapping を保持 (`slots[*].sync.channel` の backing)。
    #[allow(dead_code, reason = "読まずに持つだけ: drop されるまで slots の raw pointer の先を生かす")]
    pub bridge: WorkerBridgeHandle,
    /// `AudioEvent::WorkerPoolStalled` を送ったか (notify thread の dedup)。
    pub stall_notified: AtomicBool,
    /// 1 buffer のグラフの内訳 (`crate::graph::profile` の module doc に目的と測り方)。
    /// runner の数が決まるのはここなので、器もここが持つ。
    pub profile: crate::graph::GraphProfile,
}

impl WorkerRig {
    /// `runners` 本の runner (callback スレッド + audio worker) が `slots` の先頭から 1 本ずつ借り、残りを予備にする。
    #[must_use]
    pub fn new(pool: Option<AudioWorkerPool>, slots: Vec<SyncSlot>, runners: usize, bridge: WorkerBridgeHandle) -> Self {
        let runners = runners.min(slots.len());
        let free_pairs = (runners..slots.len().min(64)).fold(0u64, |bits, p| bits | (1u64 << p));
        Self {
            pool,
            slots,
            leases: (0..runners).map(|r| AtomicU32::new(r as u32)).collect(),
            free_pairs: AtomicU64::new(free_pairs),
            zombie_pairs: AtomicU64::new(0),
            degraded: AtomicBool::new(false),
            bridge,
            stall_notified: AtomicBool::new(false),
            profile: crate::graph::GraphProfile::new(runners),
        }
    }

    /// runner `runner` (callback スレッド = 0、audio worker i = i + 1) の依頼口。**手の頭で、その runner 自身が呼ぶ。**
    ///
    /// 借りている pair が poison されている (host の worker がまだ timeout した依頼の中に居る) なら、空いている pair に
    /// 借り替える — そうしないと、たまたまその runner に回った **無関係な** plugin まで通知なしで素通しになる。
    /// ブロックは切れ目なく重なって流れるので、「誰も走っていない間」に進行役が借り替えることはできない。
    #[must_use]
    pub fn lease(&self, runner: usize) -> PairLease<'_> {
        if let Some(lease) = self.leases.get(runner) {
            let old = lease.load(Ordering::Relaxed);
            if self.slots.get(old as usize).is_some_and(|s| s.poisoned.load(Ordering::Acquire))
                && let Some(pair) = self.take_free_pair()
            {
                lease.store(pair, Ordering::Release);
                self.zombie_pairs.fetch_or(1u64 << old, Ordering::AcqRel);
            }
        }
        PairLease { rig: self, runner }
    }

    fn take_free_pair(&self) -> Option<u32> {
        let mut free = self.free_pairs.load(Ordering::Acquire);
        while free != 0 {
            let pair = free.trailing_zeros();
            match self.free_pairs.compare_exchange_weak(free, free & !(1u64 << pair), Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(pair),
                Err(now) => free = now,
            }
        }
        None
    }

    /// 進行役が回の頭で呼ぶ (runner が走っていてよい):
    /// 1. timeout した依頼を host が終えた pair の poison を下ろし、手放されていた物は空きに戻す。
    /// 2. poison された pair を借りたまま借り替えられない runner が居るかを [`Self::is_degraded`] に書く。
    ///
    /// poison された pair が無ければ atomic の読みだけ。RT: 確保・ロックなし。
    pub fn heal(&self) {
        // 先に読む: この後で手放された pair は次の回に戻す。
        let zombies = self.zombie_pairs.load(Ordering::Acquire);
        for (p, slot) in self.slots.iter().enumerate() {
            if slot.poisoned.load(Ordering::Acquire) {
                if !slot.sync.idle() {
                    continue;
                }
                slot.poisoned.store(false, Ordering::Release);
            }
            if p < 64 && zombies & (1u64 << p) != 0 {
                self.zombie_pairs.fetch_and(!(1u64 << p), Ordering::AcqRel);
                self.free_pairs.fetch_or(1u64 << p, Ordering::AcqRel);
            }
        }
        let stuck = self.free_pairs.load(Ordering::Acquire) == 0
            && self.leases.iter().any(|l| {
                self.slots
                    .get(l.load(Ordering::Acquire) as usize)
                    .is_some_and(|s| s.poisoned.load(Ordering::Acquire))
            });
        self.degraded.store(stuck, Ordering::Release);
    }

    /// poison された pair を借りたまま借り替えられない runner が居る (その runner に回った plugin は素通し)。
    /// notify thread が持続を見て plugin_host の立て直しへ上げる。
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::Acquire)
    }
}

/// r.md #40: off-thread で確保した stretch engine を RT の `TrackScratch` へ
/// 渡す配送便。**1 回の publish = 1 便** (track ごとに分けない — 便の数がトラック数に比例すると
/// ring の深さに上限が要る)。RT は各 track の `engines` を `pop` して
/// `TrackScratch::stretch_engines` へ `push` し (予約済み容量内なので再確保なし)、
/// 空になった本体を recycle ring へ返す (`Vec` の解放を off-thread に追い出す)。
pub struct StretchPoolDelivery {
    /// `(track index, その track へ足すエンジン)`。
    pub per_track: Vec<(usize, Vec<crate::stretch_engine::StretchEngine>)>,
}

impl StretchPoolDelivery {
    /// この便が触る最大の track index (空なら `None`)。RT は scratch がそこまで伸びてから取り込む。
    #[must_use]
    pub fn max_track_idx(&self) -> Option<usize> {
        self.per_track.iter().map(|(i, _)| *i).max()
    }
}

/// 配送 ring の深さ。1 回の publish で 1 便なので、RT が数 buffer 遅れても溢れない深さでよい。
const STRETCH_POOL_RING_CAP: usize = 16;

/// 録音中の lane の集合 (`(track_id, AutomationTarget)`、GUI の `SetRecordingLanes`)。
pub type RecordingLanes = std::collections::HashSet<(u32, common::model::AutomationTarget)>;

/// **プロジェクト (= タブ) ごと**の共有面 (`docs/plan_project_tabs.md` §3.1)。
///
/// transport / seek / count-in / recording は audio thread が毎 buffer 読む wait-free 面 (atomic)。
/// `song` / `plugin_refs` / renderer / `device_latencies` / `project_dir` は off-RT 読者
/// (export / notify / decode) 向けのミラー。
///
/// **RT はこの構造体の `ArcSwap` を load しない** (不変条件 4)。load の Guard を持っている間に
/// 別スレッドが store すると、Guard が差し替え前の `Arc` の最終参照になり、Guard の drop =
/// RT 上で解放が起きる (arc-swap の debt 返済)。RT が読む snapshot はすべて [`RtBundle`] で届き、
/// 置き換えた旧値は recycle ring で off-thread に捨てる。
pub struct ProjectShared {
    pub key: ProjectKey,
    pub song: ArcSwapOption<Song>,
    pub playback: AtomicU8,
    /// Last published playhead in samples. Mirrored to shmem for the GUI
    /// playhead cursor. **書き込みは audio thread (`process_buffer`) 単独**。
    /// IPC スレッドは seek を command ring で audio thread へ渡すだけで、ここを直接書かない
    /// (直接書くと buffer 末の advance store と race して、Stop 直後
    /// に停止位置へ巻き戻る = 開始位置に戻らないバグになる)。
    pub playhead: AtomicU64,
    /// GUI からの `SeekTo` 要求の置き場。**書くのも読むのも audio thread** — 要求は command ring
    /// (`EngineCommand::Atomic`) で届き、`pump_commands` がここへ置いて、同じ buffer の
    /// `consume_transport_requests` が `swap` 消費して `playhead` に反映する。置き場を共有面に
    /// 残しているのは、窓の間 (凍結中) に届いた要求を窓が閉じるまで預かるため (`playback` も同じ)。
    /// `NO_PENDING_SEEK` = 要求なし。多重要求は last-wins。
    pub pending_seek: AtomicU64,
    /// メトロノーム on/off。 GUI が `AudioCommand::SetMetronomeEnabled` で更新、
    /// audio thread が `Metronome::render` で読む。 false なら click 生成を
    /// skip (= 無音)。 起動時 default false。
    pub metronome_enabled: AtomicBool,
    /// device_id → `PluginEntry` のミラー (export / notify 用)。RT へは
    /// 同じ `Arc<PluginEntry>` 群が bundle で渡るので quarantine フラグは
    /// 両者で共有される。
    pub plugin_refs: ArcSwap<PluginRefs>,
    /// MIDI Capture の試聴シーケンス。recv loop が載せ、RT が buffer 頭で読む
    /// (`None` = 停止)。差し替えは `generation` で検出する。
    pub preview_sequence: ArcSwapOption<crate::sampler::PreviewSequence>,
    /// Audio clip render snapshot. Built off-thread in
    /// `compile_audio_schedule` and published here for the off-RT readers
    /// (export / the decode worker's reuse). RT へは同じ `Arc` が [`RtBundle`] で届く
    /// (差し替えを recv loop の housekeeping が検出して送り直す)。 Empty until imports
    /// start landing.
    pub audio_clip_renderer: ArcSwap<AudioClipRenderer>,
    /// 録音しながら鳴らしている素材 (`docs/plan_session_cell_recording.md` §4.4)。`audio_clip_renderer` を組むときに、
    /// decode 済みの素材より先に引く。書くのは recv loop だけ。
    pub recording_sources: ArcSwap<crate::recording_sources::RecordingSources>,
    /// Monotonic schedule version, bumped on every `LoadSong`. The background
    /// decode worker stamps each job with the generation at dispatch and only
    /// publishes its fully-decoded renderer if this is still current, so a slow
    /// decode for a superseded song can't clobber a newer schedule
    /// (r.md #7 decode 再設計 B)。
    pub schedule_generation: AtomicU64,
    /// 直近 `LoadSong` で読み込んだ `Song::project_id` (v24 で導入された
    /// プロジェクト同一性の SSoT)。同じ slot で値が変わった瞬間が「このタブに
    /// 別のファイルが開かれた」(空の Untitled タブへ Open した) であり、Song
    /// スコープの id を key にした engine 側の状態 (`plugin_refs` /
    /// `recording_lanes` / RT の走行状態) をまとめて捨てる唯一の検出点。`0` = 未ロード。
    pub loaded_project_id: AtomicU64,
    /// Guards publication of a freshly compiled `audio_clip_renderer` so a slow
    /// background decode for an older generation can't clobber a newer one
    /// (closes the TOCTOU between the generation re-check and the `ArcSwap`
    /// store). Holds the highest generation published so far. Off the audio
    /// thread — the CPAL callback never takes this lock (r.md #7 B)。
    pub last_published_generation: std::sync::Mutex<u64>,
    /// r.md #40: stretch engine pool の off-thread → RT 配送口。
    ///
    /// `StretchEngine` は 1 個 ~1 MB を確保するので **RT では作れない**。
    /// `publish_audio_clip_schedule` が新 schedule の
    /// `AudioClipRenderer::engines_per_track` を見て不足分を作り、ここへ push する
    /// (renderer をミラーへ store して [`RtBundle`] で送る **前**に push するので、RT が新
    /// schedule を見るときには pool が届いている)。 producer が 2 つある
    /// (recv loop / decode worker) ので `Mutex` で直列化する — off-thread なので
    /// ロックしてよい (RT 側は `ProjectRt::stretch_pool_rx` を lock-free に drain)。
    pub stretch_pool_tx: std::sync::Mutex<rtrb::Producer<StretchPoolDelivery>>,
    /// RT が空にした配送便 (= `Vec` の heap 実体) を返す口。 RT で `drop` すると
    /// free になるので、ここへ push して off-thread で捨てる
    /// ([`RtBundle`] の recycle と同じ idiom)。
    pub stretch_pool_recycle_rx: std::sync::Mutex<rtrb::Consumer<StretchPoolDelivery>>,
    /// track ごとに **配送済み**のエンジン数 (= `TrackScratch::stretch_engines` の
    /// 長さ)。 pool は grow-only: 一度作ったエンジンは走行中のストリームを壊さない
    /// よう回収しない (縮めると `Vec` 全体を差し替えることになり、無関係な発音まで
    /// prime し直しになる)。 `last_published_generation` を保持したまま触る。
    pub delivered_engines_per_track: std::sync::Mutex<Vec<u16>>,
    /// Current project directory, used to resolve
    /// `AudioSourcePath::ProjectRelative`. `None` for unsaved projects
    /// — `ProjectRelative` paths fail to resolve in that state and the
    /// caller is expected to use `Absolute` (import_cache fallback).
    /// Updated by `AudioCommand::SetProjectDir`.
    pub project_dir: ArcSwapOption<PathBuf>,
    /// GUI からの count-in の要求 (`pending_seek` と同じく audio thread が次の buffer で消費する):
    /// 長さ (samples) = `Play` と一緒に数え始める / `0` = 打ち切る / [`NO_PENDING_COUNT_IN`] = 要求なし。
    /// 数えている残りは audio thread の [`crate::engine::ProjectRt`] だけが持つ。
    pub pending_count_in: AtomicU64,
    /// r.md #51: 録音セッションが開いているか (`StartRecording` で true、
    /// `StopRecording` で false)。 audio thread はこれを 2 つに使う:
    ///
    /// 1. **曲末 auto-stop の抑止** — 録音は曲の後ろへ継ぎ足すものなので、
    ///    最後のクリップの末尾で勝手に止まってはいけない (参照 DAW 5 製品とも
    ///    曲末で録音を止めない)。
    /// 2. `recording_live` の publish — 「今ノートを書いてよいか」は
    ///    count-in 明けを知っている engine だけが正しく言える。
    pub recording_requested: AtomicBool,
    /// master volume (f32 bits)。 recv loop が `SetMasterGain` で store、
    /// render (`render_master_buffer`) が load して master へ掛ける。live /
    /// export 共通 (§5 — 旧実装は CPAL interleave 段のみで export に乗らず、
    /// master gain が WAV に反映されなかった)。
    pub master_gain: AtomicU32,
    /// 安定 `device_id` → プラグインが報告した processing latency (samples)。
    /// `AudioCommand::SetDeviceLatency` で recv loop が差し替え、
    /// `compile_schedule` (live publish / export の両方) が PDC の入力に読む。
    ///
    /// r.md #9: 報告値は実行時の観測値なので `Song` には載せない (載せると保存され、
    /// 開き直しで host の報告と食い違って「開いただけで `*`」 になる)。 track /
    /// master の合計は compile 側が device chain から導出するので、 GUI は集計しない。
    /// 読むのは off-RT (recv loop / export thread) のみ。
    pub device_latencies: ArcSwap<crate::graph::DeviceLatencies>,
    /// 安定 `device_id` → プラグインが答えた響きの長さ (`AudioCommand::SetDeviceTail`)。読むのは書き出しと焼き込みだけ
    /// (off-RT)。
    pub device_tails: ArcSwap<crate::graph::DeviceTails>,
    /// r.md #131: host への読み込みが確定していない device (`AudioCommand::SetLoadingDevices` で recv loop が差し替え)。
    /// `compile_schedule` (live publish / export の両方) が読み、これを持つトラックをグラフに入れない。
    /// 所有者は daw_gui (`pending_plugin_loads`) で、engine は project が切り替わっても自分では捨てない
    /// (GUI が新しい曲の集合を `LoadSong` より先に送ってくる)。読むのは off-RT のみ。
    pub loading_devices: ArcSwap<crate::graph::LoadingDevices>,
    /// `AudioBridge` の telemetry slot (claim 時に確定、RT はこの index で書く)。
    pub telemetry_slot: usize,
    /// r.md #129 §8.7: SC Listen する Comp の device id (`0` = 無し)。IPC スレッドが
    /// `AudioCommand::SetScListen` で書き、RT が buffer 頭で 1 回読む。**「聴き方」なので Song に
    /// 載せない** — engine は `SetScListen` と `CloseProject` 以外で値を変えない (LoadSong / project
    /// 切替でも解除しない: respawn 後の GUI の再送を無効にしないため)。Song に無い id もそのまま
    /// 保持し、compile 後に一致する op があれば効く。
    pub sc_listen_device: AtomicU64,
    /// r.md #151: Δ (差分試聴) 中の device id (`0` = 空き)。`sc_listen_device` と同じ扱い (IPC スレッドが
    /// `AudioCommand::SetDeltaDevices` で書き、RT が buffer 頭で読む。Song に載せない)。slot ごとに独立に
    /// 読むので、書き換えの途中を読んでも「1 buffer だけ古い / 新しい id が混ざる」だけで壊れない。
    pub delta_devices: [AtomicU64; common::model::MAX_DELTA_DEVICES],
    /// r.md #161: クリップと列のフォローアクションを効かせるか (既定 on)。`sc_listen_device` と同じ扱い
    /// (IPC スレッドが `AudioCommand::SetFollowActionsEnabled` で書き、RT が buffer 頭で 1 回読んで
    /// `LauncherRuntime::set_follow_enabled` へ渡す。Song に載せない)。**書き出しは読まない** — 書き出しの
    /// `LauncherRuntime` は既定 (on) のまま走るので、off のまま書き出しても同じ音になる。
    pub follow_actions_enabled: AtomicBool,
}

impl ProjectShared {
    /// `ProjectShared` と、RT (`ProjectRt`) が持つべき stretch ring の片割れを作る。
    pub fn new_with_stretch_rings(
        key: ProjectKey,
        telemetry_slot: usize,
    ) -> (
        Self,
        rtrb::Consumer<StretchPoolDelivery>,
        rtrb::Producer<StretchPoolDelivery>,
    ) {
        let (tx, rx) = rtrb::RingBuffer::new(STRETCH_POOL_RING_CAP);
        let (recycle_tx, recycle_rx) = rtrb::RingBuffer::new(STRETCH_POOL_RING_CAP);
        let mut shared = Self::new(key, telemetry_slot);
        shared.stretch_pool_tx = std::sync::Mutex::new(tx);
        shared.stretch_pool_recycle_rx = std::sync::Mutex::new(recycle_rx);
        (shared, rx, recycle_tx)
    }

    pub fn new(key: ProjectKey, telemetry_slot: usize) -> Self {
        // 呼び出し側が `new_with_stretch_rings` を使わない (テスト等) 場合は、
        // 相手のいない ring を持つ = 配送は起きないが panic もしない。
        let (tx, _rx) = rtrb::RingBuffer::new(1);
        let (_recycle_tx, recycle_rx) = rtrb::RingBuffer::new(1);
        Self {
            key,
            song: ArcSwapOption::empty(),
            playback: AtomicU8::new(PlaybackCommand::Stop as u8),
            playhead: AtomicU64::new(0),
            pending_seek: AtomicU64::new(NO_PENDING_SEEK),
            metronome_enabled: AtomicBool::new(false),
            plugin_refs: ArcSwap::from_pointee(HashMap::new()),
            preview_sequence: ArcSwapOption::empty(),
            audio_clip_renderer: ArcSwap::from_pointee(AudioClipRenderer::empty()),
            recording_sources: ArcSwap::default(),
            schedule_generation: AtomicU64::new(0),
            loaded_project_id: AtomicU64::new(0),
            last_published_generation: std::sync::Mutex::new(0),
            stretch_pool_tx: std::sync::Mutex::new(tx),
            stretch_pool_recycle_rx: std::sync::Mutex::new(recycle_rx),
            delivered_engines_per_track: std::sync::Mutex::new(Vec::new()),
            project_dir: ArcSwapOption::empty(),
            pending_count_in: AtomicU64::new(NO_PENDING_COUNT_IN),
            recording_requested: AtomicBool::new(false),
            master_gain: AtomicU32::new(1.0_f32.to_bits()),
            device_latencies: ArcSwap::from_pointee(crate::graph::DeviceLatencies::new()),
            device_tails: ArcSwap::default(),
            loading_devices: ArcSwap::from_pointee(crate::graph::LoadingDevices::new()),
            telemetry_slot,
            sc_listen_device: AtomicU64::new(0),
            delta_devices: std::array::from_fn(|_| AtomicU64::new(0)),
            follow_actions_enabled: AtomicBool::new(true),
        }
    }
}

/// 開いている project の一覧 (recv loop が書く off-RT ミラー。notify / export が読む)。
pub type Projects = HashMap<ProjectKey, Arc<ProjectShared>>;

/// Engine resources shared with off-RT readers: the offline-export thread
/// and the notify thread. デバイス全体で 1 つ。project ごとの面は
/// [`ProjectShared`] (`projects` から引く)。
pub struct EngineShared {
    /// 開いている project (recv loop が `OpenProject` / `CloseProject` で差し替え)。
    pub projects: ArcSwap<Projects>,
    /// worker rig のミラー (export / notify 用)。
    pub worker: ArcSwapOption<WorkerRig>,
    /// Global Sampler のリングのミラー ([`DeviceBundle`] に載せる元)。
    pub sampler: ArcSwapOption<SamplerRig>,
    /// 鳴っている FM4 の中身 (画面ごとの書き出しだけが読む)。検査では `None`。
    pub fm4_view: Option<Arc<common::fm4_view::Fm4ViewBridge>>,
    /// Set by the export thread while it owns the audio path. CPAL
    /// callback skips its `process_buffer` and writes silence so the
    /// export render can drive `plugin.process()` exclusively.
    /// **全 project が止まる** (オフライン描画はエンジン全体で 1 本)。
    pub export_running: AtomicBool,
    /// Cancel request for the in-flight offline render. The daw_audio
    /// receive loop resets it to `false` *before* spawning each export
    /// thread (in the `ExportWav` / `BounceClipFxOnline` handlers), so the
    /// reset is FIFO-ordered against a later `AudioCommand::CancelExport`
    /// and a stale cancel from a previous render can't abort the next one.
    /// `run_export` / the freewheel loop only **read** it (every buffer)
    /// and abort (deleting the partial WAV) when set.
    pub export_cancel: AtomicBool,
    /// 焼く plugin を初期化し終えた、と最後に知らされた番号 (`AudioCommand::BakePluginsReady`)。
    pub bake_ready: AtomicU64,
    /// 焼いた plugin を実時間の処理に戻し終えた、と最後に知らされた番号 (`AudioCommand::BakePluginsReleased`)。
    pub bake_released: AtomicU64,
    /// CPAL callback が buffer を処理している間 `true` (`EngineRt::process_buffer` の頭で立て、抜けるときに下ろす)。
    ///
    /// 書き出しとの排他は Dekker 型: callback は **これを立ててから** `export_running` を読み、書き出しは
    /// `export_running` を立ててから **これが下りているのを見る**。どちらかが必ず相手を見るので、書き出しが下りて
    /// いるのを見た後に始まる buffer は必ず予約を見て無音で抜ける — 共有の plugin-host worker slot / plugin
    /// instance を 2 本の描画が同時に叩かない ("プラグインで処理がぶつかる")。park 中 (callback が呼ばれない) は
    /// 最初から下りているので、書き出しは待たない。
    pub live_rendering: AtomicBool,
    /// デバイスのコールバック (と書き出しの描画) のスレッドが RT スケジューリングに入っていない (E: cpal が rtkit で
    /// 入れたかを見る (`common::rt_thread`) — 失敗ログは RT で出せないので notify thread が 1 回だけ warn する)。
    pub rt_join_failed: AtomicBool,
    /// `rt_join_failed` の warn を出したか (notify thread の dedup)。
    pub rt_warned: AtomicBool,
    /// `ScopeBridge` (マスターメーター) と Global Sampler の `Master` ソースが
    /// 書く project (`ProjectKey.0`、0 = 無し)。`AudioCommand::SetScopeProject` =
    /// アクティブなタブ。
    pub scope_project: AtomicU64,
}

impl EngineShared {
    pub fn new() -> Self {
        Self {
            projects: ArcSwap::from_pointee(HashMap::new()),
            worker: ArcSwapOption::empty(),
            sampler: ArcSwapOption::empty(),
            fm4_view: None,
            export_running: AtomicBool::new(false),
            export_cancel: AtomicBool::new(false),
            bake_ready: AtomicU64::new(0),
            bake_released: AtomicU64::new(0),
            live_rendering: AtomicBool::new(false),
            rt_join_failed: AtomicBool::new(false),
            rt_warned: AtomicBool::new(false),
            scope_project: AtomicU64::new(0),
        }
    }

    /// `key` の project (recv loop のミラーから)。閉じたタブ / 未 open は `None`。
    #[cfg(test)]
    #[must_use]
    pub fn project(&self, key: ProjectKey) -> Option<Arc<ProjectShared>> {
        self.projects.load().get(&key).cloned() // arch-lint: allow-arcswap-load (off-RT: recv loop のミラー)
    }

    #[must_use]
    pub fn scope_project(&self) -> ProjectKey {
        ProjectKey(self.scope_project.load(Ordering::Acquire))
    }
}

impl Default for EngineShared {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod idle_park_tests {
    use super::*;

    /// アクティブ / 再生 / count-in / 書き出し / 可聴音 のどれか 1 つでも
    /// あれば park しない。
    #[test]
    fn park_conditions_are_all_required() {
        // (app_active, playing, preroll, export, peak_l, peak_r, expect_idle)
        let cases = [
            (false, false, 0, false, 0.0, 0.0, true),
            (true, false, 0, false, 0.0, 0.0, false),   // アクティブ
            (false, true, 0, false, 0.0, 0.0, false),   // 再生中
            (false, false, 1, false, 0.0, 0.0, false),  // count-in
            (false, false, 0, true, 0.0, 0.0, false),   // 書き出し中
            (false, false, 0, false, 0.01, 0.0, false), // L が鳴っている
            (false, false, 0, false, 0.0, -0.01, false), // R が鳴っている (負値)
        ];
        for (active, playing, preroll, export, l, r, expect) in cases {
            assert_eq!(
                buffer_is_idle(active, playing, preroll, export, l, r),
                expect,
                "active={active} playing={playing} preroll={preroll} export={export} l={l} r={r}"
            );
        }
    }

    /// r.md #51: 録音中は曲末で止まらない。ループが有効なら録音中でも wrap する。
    #[test]
    fn recording_suppresses_song_end_stop_but_not_loop_wrap() {
        // (recording, loop_end, playhead, song_ended, expect_reached_end)
        let cases = [
            // ループ無し + 曲末: 再生は止まる / 録音中とランチャー走行中は止まらない
            // (`keep_rolling`)。
            (false, None, 1_000, true, true),
            (true, None, 1_000, true, false),
            // ループ無し + 曲の途中: どちらも止まらない。
            (false, None, 1_000, false, false),
            (true, None, 1_000, false, false),
            // ループ有効: 録音中でも終端で wrap する (曲末判定は使わない)。
            (true, Some(900), 1_000, false, true),
            (true, Some(1_200), 1_000, true, false),
        ];
        for (keep_rolling, loop_end, playhead, ended, expect) in cases {
            assert_eq!(
                reached_transport_end(|| keep_rolling, loop_end.map(|end: u64| playhead >= end), ended),
                expect,
                "keep_rolling={keep_rolling} loop_end={loop_end:?} ph={playhead} ended={ended}"
            );
        }
    }

    /// 残響が鳴り止むまでカウンタは進まず、鳴り止んでから閾値まで数える。
    #[test]
    fn counter_restarts_after_audible_buffer() {
        let threshold = IDLE_PARK_DELAY_SECS * 48_000;
        let frames = 512;
        let counter = AtomicU64::new(0);
        // 無音が続いて閾値の手前まで到達。
        let mut n = 0;
        while n < threshold - frames {
            n = advance_idle_counter(&counter, true, frames);
        }
        assert!(n < threshold, "まだ park しない");
        // ここで 1 buffer だけ音が鳴る (= 残響 / 自走プラグイン) → 振り出しに戻る。
        n = advance_idle_counter(&counter, false, frames);
        assert_eq!(n, 0);
        // 鳴り止んだ後、改めて閾値ぶん数え直して park に至る。
        let mut buffers = 0;
        while n < threshold {
            n = advance_idle_counter(&counter, true, frames);
            buffers += 1;
        }
        assert_eq!(buffers, threshold.div_ceil(frames));
    }

    /// 別スレッド (receive loop の `wake_stream`) が挟んだ 0 リセットを
    /// 取りこぼさない = 起こした直後に古いカウントが復活しない。
    #[test]
    fn external_reset_is_not_clobbered() {
        let threshold = IDLE_PARK_DELAY_SECS * 48_000;
        let frames = 512;
        let counter = AtomicU64::new(threshold - frames);
        // コマンド受信でカウンタが 0 に落とされた直後に、アイドルのままの
        // buffer が 1 つ走るケース。加算は 0 からやり直す。
        counter.store(0, Ordering::Release);
        let n = advance_idle_counter(&counter, true, frames);
        assert_eq!(n, frames, "リセット前の値へ戻ってはいけない");
        assert!(n < threshold, "起こした直後に park し直してはいけない");
    }
}

#[cfg(test)]
mod pair_lease_tests {
    use super::*;

    fn test_event(tag: &str, what: &str, i: usize) -> common::os_event::NamedEvent {
        common::os_event::NamedEvent::create(&format!("daw01_lease_test_{what}_{}_{tag}_{i}", std::process::id())).expect("event")
    }

    /// runner 2 本 + 予備 1 本の rig (plugin host は居ない。pair の依頼番号は直接書く)。
    fn rig(tag: &str) -> WorkerRig {
        let bridge = WorkerBridgeHandle::create(&format!("daw01_lease_test_{}_{tag}", std::process::id())).expect("bridge");
        let slots = (0..3)
            .map(|i| SyncSlot {
                sync: WorkerSyncRef {
                    worker_idx: i as u32,
                    channel: &bridge.bridge().channels[i] as *const _,
                    generation: 1,
                    event_wake: test_event(tag, "wake", i),
                    event_done: test_event(tag, "done", i),
                },
                poisoned: AtomicBool::new(false),
            })
            .collect();
        WorkerRig::new(None, slots, 2, bridge)
    }

    /// pair `p` の host が timeout した依頼の中に居る状態にする (依頼番号が完了より先)。
    fn hang(rig: &WorkerRig, p: usize) {
        rig.slots[p].poisoned.store(true, Ordering::Release);
        rig.bridge.bridge().channels[p].request.store((1u64 << 32) | 7, Ordering::SeqCst);
    }

    fn finish(rig: &WorkerRig, p: usize) {
        rig.bridge.bridge().channels[p].completed.store((1u64 << 32) | 7, Ordering::SeqCst);
    }

    fn pair_of(rig: &WorkerRig, runner: usize) -> usize {
        let slot = rig.lease(runner).slot().expect("slot");
        rig.slots.iter().position(|s| std::ptr::eq(s, slot)).expect("pair")
    }

    /// 詰まった pair を借りていた runner は次の手の頭で予備に借り替える (無関係な plugin を素通しにしない)。予備が尽きたら degraded になる。host が依頼を
    /// 終えた pair は空きに戻り、次に詰まった runner が使える。
    #[test]
    fn 詰まった_pair_は予備に借り替え_終われば空きに戻る() {
        let rig = rig("swap");
        assert_eq!((pair_of(&rig, 0), pair_of(&rig, 1)), (0, 1));

        hang(&rig, 0);
        assert_eq!(pair_of(&rig, 0), 2, "次の手の頭で予備に借り替える");
        rig.heal();
        assert!(!rig.is_degraded());

        hang(&rig, 1);
        rig.heal();
        assert_eq!(pair_of(&rig, 1), 1, "予備が無ければ詰まった pair のまま (呼び側の gate が弾く)");
        assert!(rig.is_degraded(), "借り替えられない runner が居る");

        finish(&rig, 0);
        rig.heal();
        assert!(!rig.slots[0].poisoned.load(Ordering::Acquire), "host が終えた pair の poison を下ろす");
        assert_eq!(pair_of(&rig, 1), 0, "空きに戻った pair へ借り替える");
        assert!(!rig.is_degraded());
    }
}
