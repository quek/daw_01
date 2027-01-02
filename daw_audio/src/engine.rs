//! Audio engine state + per-buffer driver (CPAL コールバック側)。
//!
//! 役割分担 (`docs/plan_arch_refactor.md` §4/§5、複数プロジェクトは
//! `docs/plan_project_tabs.md` §3):
//! - `SharedState` — デバイス全体の wait-free フラグ面 (panic / park / app_active)。
//!   IPC 受信ループが書き、audio thread が毎 buffer 読む。
//! - [`ProjectShared`] — **プロジェクト (= タブ) ごと**の wait-free 面 + off-RT 読者
//!   (export thread / notify thread) 向けのミラー (`plugin_refs` / renderer / 表)。
//!   transport (playback / playhead / seek / loop / preroll / recording) はここ。
//! - [`EngineShared`] — デバイス全体の off-RT ミラー (`worker` / `sampler` / export 予約)
//!   と、開いている project の一覧 (`projects`)。
//! - [`ProjectRt`] — project ごとの RT 私有状態 (scratch / cached bundle / launcher /
//!   mod tick / 自分の bus)。[`RtBundle`] が rtrb の forward ring で配送され、superseded
//!   bundle は recycle ring で off-thread drop される。
//! - [`DeviceRt`] — CPAL クロージャ専有の状態: 開いている `ProjectRt` の列と
//!   デバイス最終ミックス (`master_l/r`)。[`DeviceRt::process_buffer`] が 1 buffer を
//!   駆動し、project ごとに描き溜めた bus ([`pipeline`]) を**加算**する。
//!
//! plugin dispatch は **有界** (`DISPATCH_TIMEOUT_MS`)。timeout した device は
//! [`PluginEntry::quarantined`]、pair は [`SyncSlot::poisoned`] で隔離され
//! (poisoning contract は `common::plugin_ref` module doc)、通知は notify
//! thread (`main.rs`) がフラグを poll して `AudioEvent` を送る。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::audio_bridge::{AudioBridgeHandle, ProjectTelemetry, TelemetryPlane};
use common::device_scope_bridge::{DeviceScopeBridgeHandle, MAX_DEVICE_SCOPES};
use common::model::Song;
use common::protocol::{ProjectKey, SamplerSource};
use common::song_index::SongIndex;
use common::timing::{SongBounds, effective_loop_bounds, ended_at};

use crate::audio_clip_renderer::AudioClipRenderer;
use crate::audio_rec::{TakeBlock, TakeCtl, TakeDrive};
use crate::graph::input_stage::InputStage;
use crate::graph::{DeviceScopeTap, NativeIo, Schedule};
use crate::launcher::LauncherGrowth;
use crate::metronome::{ClickWindow, Metronome};
use crate::mixer::TrackScratch;
use crate::mod_plan_publish::ModPlanDelivery;
use crate::mod_tick::FollowerMaps;
use crate::native_dsp::MasterLimiterState;
use crate::sampler::{SamplerRig, SamplerRt};
use crate::sequencer::NoteTransition;

pub use crate::engine_shared::*;

/// 同時に開けるプロジェクト数 (`audio_bridge::MAX_PROJECTS` と同じ SSoT)。
/// [`DeviceRt::projects`] はこの容量で事前確保し、RT で伸びない。
pub const MAX_PROJECTS: usize = common::audio_bridge::MAX_PROJECTS;

/// 鍵盤プレビュー note の `note_id`。on / off で同じ値なので、voice の対応が取れる。
pub(crate) use common::process_data::NOTE_ID_PREVIEW as PREVIEW_NOTE_ID;

/// IPC 受信ループから audio thread へ渡す軽量コマンド。毎 buffer 頭の
/// `pump_commands` で drain される。project 宛のものは `project` で
/// [`DeviceRt::projects`] を線形走査 (≤ `MAX_PROJECTS`) して配る。
// `Box` にすると、受け取った audio thread が解放することになる。
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum EngineCommand {
    /// transport 要求 (seek / Play / Stop) とランチャーの操作 (r.md #87: セル / 列の発火、停止、
    /// アレンジへ返す)。1 件に載った分は **同じ buffer で** 効く ([`AtomicBatch`])。
    ///
    /// transport 要求もここを通すので、共有面の `pending_seek` / `playback` へ書くのは audio thread
    /// だけで、ランチャー操作との前後は ring の順で決まる。発火の判断には `Song` (セルの
    /// [`common::model::LaunchSettings`]) が要るので、IPC スレッドでは解決せず audio thread の
    /// [`crate::launcher::LauncherRuntime`] へそのまま積む。
    Atomic { project: ProjectKey, batch: AtomicBatch },
    /// セルへの録音 1 つ。予約の操作 ([`LaunchRequest::Record`](crate::launcher::LaunchRequest)) と同じ ring を通すので、必ず
    /// 先に着く。
    CellTake { project: ProjectKey, take: Arc<crate::audio_rec::cell::CellTakeCtl> },
    /// 鍵盤レーン click のプレビュー note-on (gui_01 #055)。`velocity` は normalized 0..=1。
    /// 流すのは [`ProjectRt::push_preview`]。
    PreviewNoteOn {
        project: ProjectKey,
        track_id: u32,
        pitch: u8,
        velocity: f64,
    },
    /// 鍵盤プレビューの note-off (gui_01 #055)。
    PreviewNoteOff {
        project: ProjectKey,
        track_id: u32,
        pitch: u8,
    },
    /// Global Sampler の試聴 (`docs/plan_global_sampler.md` §3.2)。リングの
    /// `[start, end)` を master へ加算する。デバイス全体。
    SamplerPreview { start: u64, end: u64 },
    SamplerPreviewStop,
    /// ブラウザの試聴 ([`crate::file_preview`])。RT で解放しない: 最後の参照は recv loop の `FilePreviewHub` が持つ。
    FilePreview(crate::file_preview::PreviewCommand),
}

/// [`EngineCommand`] の ring の深さ (人の操作速度なら RT が 1 buffer 遅れても溢れない)。
pub const ENGINE_COMMAND_RING_CAP: usize = 512;

/// recv loop → RT の [`EngineCommand`] の送り口。
///
/// RT 側は事前確保した rtrb の ring から値を move で取り出すだけ (確保も解放もしない)。以前の
/// `tokio::sync::mpsc::unbounded_channel` は、受信側が読み終えたブロックを送信側の末尾へ戻せないと
/// (予備が 3 つ連なっている等) **受信側 = RT 上で解放**していた。
///
/// ring が満杯の間 (RT が止まっている / park 中) は、順序を保って off-RT の backlog に溜め、次の送信か
/// [`Self::flush`] (recv loop の housekeeping) で流す。コマンドは delta (撃つ / 離す) なので捨てない。
pub struct EngineCommandSender {
    tx: rtrb::Producer<EngineCommand>,
    backlog: std::collections::VecDeque<EngineCommand>,
}

impl EngineCommandSender {
    /// 送り口と、RT ([`DeviceRt::new`]) に渡す受け口。
    #[must_use]
    pub fn channel() -> (Self, rtrb::Consumer<EngineCommand>) {
        let (tx, rx) = rtrb::RingBuffer::new(ENGINE_COMMAND_RING_CAP);
        (Self { tx, backlog: std::collections::VecDeque::new() }, rx)
    }

    pub fn send(&mut self, cmd: EngineCommand) {
        self.flush();
        if !self.backlog.is_empty() {
            self.backlog.push_back(cmd);
            return;
        }
        if let Err(rtrb::PushError::Full(cmd)) = self.tx.push(cmd) {
            self.backlog.push_back(cmd);
        }
    }

    /// `cmds` をひと続きで送る。RT には全部がいっぺんに見えるので、同じ buffer で効く (ring に空きが無く backlog に回った
    /// ときを除く)。
    pub fn send_all(&mut self, cmds: Vec<EngineCommand>) {
        self.flush();
        if self.backlog.is_empty()
            && let Ok(chunk) = self.tx.write_chunk_uninit(cmds.len())
        {
            chunk.fill_from_iter(cmds);
        } else {
            self.backlog.extend(cmds);
        }
    }

    /// backlog を入るだけ ring へ流す (順序どおり)。
    pub fn flush(&mut self) {
        while let Some(cmd) = self.backlog.pop_front() {
            if let Err(rtrb::PushError::Full(cmd)) = self.tx.push(cmd) {
                self.backlog.push_front(cmd);
                return;
            }
        }
    }
}

/// 曲に入る前に数える count-in。持ち主は再生: `Play` で始まり、曲に入るか、Stop か打ち切りで終わる。
#[derive(Debug, Clone, Copy, Default)]
pub struct CountIn {
    /// 数え始めの長さ (samples)。**曲に入った後も残り**、Stop か打ち切りで 0 になる — 描き溜めを捨てて count-in の途中へ
    /// 戻るとき、まだ数えるかがこれで決まる。
    pub total: u64,
    /// まだ計画していない残り (samples)。
    pub left: u64,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackCommand {
    Stop = 0,
    Play = 1,
    /// r.md #118: 停止した位置から続ける再生 (Shift+Space)。 ランチャーのセルを撃ち直さず
    /// (`arm_reseed` しない)、 止まったときの位相のまま鳴らす。 それ以外は `Play` と同じ。
    PlayContinue = 2,
}

impl PlaybackCommand {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Play,
            2 => Self::PlayContinue,
            _ => Self::Stop,
        }
    }
}

/// デバイス全体の snapshot (worker rig / Global Sampler ring) を RT へ配送する便。
/// [`RtBundle`] と同じ forward / recycle ring の規約 (旧値は recycle で off-thread drop)。
/// どちらも snapshot field (最新が過去を包含する) なので畳み込みは不要。
pub struct DeviceBundle {
    pub worker: Option<Arc<WorkerRig>>,
    pub sampler: Option<Arc<SamplerRig>>,
}

/// project slot の生成 / 撤去を RT へ伝える便 (`docs/plan_project_tabs.md` §3.2)。
/// `Open` の `ProjectRt` は off-thread で丸ごと確保済み。`Close` された `ProjectRt`
/// は [`DeviceRt::project_recycle_tx`] で戻り、off-thread で drop される。
pub enum ProjectDelivery {
    Open(Box<ProjectRt>),
    Close(ProjectKey),
}

/// Off-thread で構築され、RT audio thread へ wait-free に配送される
/// snapshot 一式 (plan §4 の RtBundle)。`compile_schedule` /
/// `TempoMap::from_song` / plugin_refs map の rebuild は全部 recv loop 側で走り、
/// RT は swap (move / Arc clone) だけを行う。superseded bundle は recycle ring で
/// recv loop に返送され、`Drop` (free / shmem unmap) も off-thread で走る。
///
/// **RT が読む snapshot はすべてここで届く** — RT は共有面 ([`ProjectShared`]) の `ArcSwap` を
/// load しない (load の Guard が差し替え前の `Arc` の最終参照になり、RT で解放が起きる)。
///
/// **不変条件 (field を足すときは必ずどちらか決めること)**: forward ring は
/// 両端が「最新だけ残す」 coalescing channel なので、
/// - **snapshot** field (`song` / `tempo_map` / `plugin_refs` / `preview_sequence` / `loop_region` /
///   `recording_lanes` / `audio_clip_renderer` / `device_scope_watch`) は
///   最新値が過去を包含する ⇒ そのまま最新で上書きしてよい。
/// - **delta** field (`schedule` と、それと対の `follower_maps`、
///   器の成長便 `scratch_growth` / `launcher_growth` / `plane`、`mod_plan`) は
///   「無い = 変更なし」を意味する ⇒ **中間 bundle を捨てるときに
///   [`RtBundle::supersede`] で畳み込まないと変更が永久に失われる**。
///   schedule が delta なのは本質的で、schedule は RT だけが持つ走行状態
///   (PDC ring / follower env) を内包するため off-thread では snapshot を
///   作れない。
pub struct RtBundle {
    /// 現 song snapshot (`None` = song 未ロード)。
    pub song: Option<Arc<Song>>,
    /// `song` の索引 (**同じ便の song と組でしか使えない** — 位置で持つ)。RT が lane / routing / node を
    /// id や target で探さないためのもの (`common::song_index`)。同じ song の再配送では同じ索引を共有する。
    pub song_index: Arc<SongIndex>,
    /// `song` の範囲 (曲末の自動停止 / ループ範囲未指定のループ端)。buffer ごとに全 clip を舐めないよう off-RT で求める。
    pub song_bounds: SongBounds,
    pub tempo_map: Arc<common::tempo_map::TempoMap>,
    /// `None` = 値のみ更新 (SetTrackVolume 等) — RT は現行 schedule を
    /// 保持する (§5 D: 値更新で `compile_schedule` を走らせない)。
    /// `Some` = topology 変更 — install 時に `adopt_state_from` で
    /// DelayLine / FollowerSlot の走行状態を旧 schedule から移送する。
    pub schedule: Option<Schedule>,
    /// **delta**: `true` = このタブに別のファイルが読み込まれた (`Song::project_id` が
    /// 変わった) ので、Song スコープの id で引き継いでいる **走行状態を捨てる**。
    ///
    /// `adopt_state_from` の移送キー (`DelayKey::MixSrc{track_id}` /
    /// `ModSource::id`) も `TrackScratch` を引き継ぐトラックの id も Song スコープの名前なので、
    /// project を跨ぐと別物同士が一致してしまう。引き継ぐと前 project の PDC
    /// リングに残った音声や follower の envelope が新 project の頭に混ざる。
    pub reset_song_scoped_state: bool,
    /// **成長便**: この project の per-track scratch の **追加分の行だけ** (`None` = 据え置き、
    /// [`crate::mixer::ScratchGrowth`])。既存の行の走行状態 (stretch engine / 鳴っている
    /// ノート) を保ったまま、RT で確保せずに伸びる。押し出された Vec は off-thread で drop する。
    ///
    /// 曲が要る本数だけ、song と **同じ便で** 届ける (別便にすると song だけ先に着いた buffer が
    /// 無音になる)。
    pub scratch_growth: Option<crate::mixer::ScratchGrowth>,
    /// **成長便**: ランチャーの行の器 (行数が増えたときだけ)。
    pub launcher_growth: Option<LauncherGrowth>,
    /// **差し替え便**: 伸びる telemetry 面 (容量が足りなくなって作り直したときだけ)。install した瞬間に
    /// `ProjectTelemetry::plane_id` を差し替える (`docs/plan_unbounded_tracks.md` §3)。
    pub plane: Option<Arc<TelemetryPlane>>,
    /// **delta**: `Schedule::follower_keys` と plan の対応表。plan か schedule を載せる便は必ず同梱する
    /// (publish 側が最新の plan と schedule から作る)。
    pub follower_maps: Option<FollowerMaps>,
    /// device_id → entry (Arc clone — recv loop のミラーと同一 entry)。
    pub plugin_refs: Arc<PluginRefs>,
    /// MIDI Capture の試聴シーケンス (Arc clone)。`None` = 停止。snapshot field。
    pub preview_sequence: Option<Arc<crate::sampler::PreviewSequence>>,
    /// 再生ループの状態 (ON/OFF + 範囲、snapshot)。ループは `Song` ではなく GUI の session state が
    /// 所有し、`AudioCommand::SetLoop` で届く。1 つの値で運ぶので buffer 内で ON/OFF と範囲が食い違わない。
    pub loop_region: common::model::LoopRegion,
    /// 録音中の lane (snapshot、`AudioCommand::SetRecordingLanes`)。`fill_track_param_ramps` がこの lane の
    /// curve eval を bypass する。lane id でなく target で持つのは、GUI で lane を消してから届くまでの
    /// race を避けるため。
    pub recording_lanes: Arc<RecordingLanes>,
    /// r.md #157: 再生中のコードの試聴の計画 (snapshot、`AudioCommand::SetChordAudition` + song から off-RT で組む)。
    /// live の `NativeIo` にだけ載る (書き出しは既定値 = 鳴らさない)。
    pub chord_audition: Arc<crate::chord_audition::ChordAuditionPlan>,
    /// audio clip renderer (snapshot)。`ProjectShared::audio_clip_renderer` のミラーと同じ `Arc`。
    pub audio_clip_renderer: Arc<AudioClipRenderer>,
    /// r.md #129 §11.2: device scope (EQ Par のスペクトラム) の対象 device id を slot 順に (`0` = 空き、
    /// snapshot、`AudioCommand::SetDeviceScopes`)。
    pub device_scope_watch: [u64; MAX_DEVICE_SCOPES],
    /// **delta**: r.md #89 のクロス変調評価計画と、それに合わせて
    /// **off-thread で `install` 済み**の RT 状態。`None` = 据え置き。
    ///
    /// `ModRuntime::install` は `Vec::resize` するので RT では走らせない。
    /// 走行状態 (位相) は、前の計画から id で引き継ぐ ([`crate::mod_tick::ModTickRunner::install`])。
    pub mod_plan: Option<ModPlanDelivery>,
    /// **delta**: 積分 tier の位相表 (off-thread build)。`None` = 据え置き。
    /// plan とは別便で届く — 表の構築は曲長ぶんの刻みループなので、plan の
    /// 配送を待たせない (構築中は旧表 + 閉形式シードで凌ぐ)。
    pub mod_phase_table: Option<Arc<common::mod_graph::ModPhaseTable>>,
    /// **差し替え便** (r.md #156): デバイス入力の受け皿 (曲の「オーディオ入力のトラックの組」が変わったときだけ。
    /// `None` = 据え置き)。buffer をまたぐ状態は持たないので、新しい便がそのまま勝つ。
    pub input_stage: Option<InputStage>,
    /// r.md #156: 進行中のオーディオ入力の録音 (snapshot、`AudioCommand::StartAudioTakes`)。`None` = 無し。
    pub audio_take: Option<Arc<TakeCtl>>,
}

impl RtBundle {
    /// `self` (新) が `older` (旧) を supersede するときの **畳み込み**。
    /// 「`older` を install してから `self` を install する」のと、
    /// 「畳み込んだ `self` だけを install する」のを等価にする。
    ///
    /// snapshot field は `self` の値がそのまま勝つ (最新が過去を包含する)。
    /// delta field (`schedule` = `None` は「据え置き」の意) は、`self` が
    /// 持っていなければ `older` のものを引き継ぐ。
    ///
    /// これが無いと、topology 更新 (LoadSong) と値のみ更新
    /// (`OpenPluginShmem` / `SetTrackMuted` 等) が同一バッファ周期に積まれた
    /// とき、coalescing で **compile 済み schedule が捨てられ**、RT は前の
    /// song の schedule を使い続ける (= 曲を開いて再生すると先頭 track しか
    /// 鳴らず、値のみ更新を 1 回起こすと直る、という症状になる)。
    ///
    /// 戻り値は空にした `older` (呼び出し側が recycle ring へ返して
    /// off-thread で drop する)。RT thread から呼ばれるので、操作は move と
    /// `Vec` のポインタ swap のみ — alloc / free / lock は無い。
    pub fn supersede(&mut self, mut older: RtBundle) -> RtBundle {
        // song / song_index は snapshot (新しい便がそのまま勝つ — 必ず同じ便の song と組)。
        if self.schedule.is_none() {
            self.schedule = older.schedule.take();
        }
        // scratch の成長便は **追加分の連結** (`ScratchGrowth::absorb_older`)。空になった古い便は `older` に残す。
        match (self.scratch_growth.as_mut(), older.scratch_growth.as_mut()) {
            (Some(mine), Some(theirs)) => mine.absorb_older(theirs),
            (None, Some(_)) => std::mem::swap(&mut self.scratch_growth, &mut older.scratch_growth),
            _ => {}
        }
        // ランチャーの器 / telemetry 面は publish 側が単調に大きくするので、新しい便が持っていれば
        // それが勝つ。持っていなければ古い便のものを引き継ぐ。
        if self.launcher_growth.is_none() {
            self.launcher_growth = older.launcher_growth.take();
        }
        if self.plane.is_none() {
            self.plane = older.plane.take();
        }
        // follower の対応表は plan / schedule と同じ便で作られる。新しい便が持っていれば最新の組。
        if self.follower_maps.is_none() {
            self.follower_maps = older.follower_maps.take();
        }
        // r.md #89: plan / 位相表も delta (`None` = 据え置き)。新しい便が
        // 持っていなければ古い便のものを引き継ぐ — 落とすと「plan を差し替えた
        // のに RT が旧 plan のまま」になり、変調が別のソースを指す。
        if self.mod_plan.is_none() {
            self.mod_plan = older.mod_plan.take();
        }
        if self.mod_phase_table.is_none() {
            self.mod_phase_table = older.mod_phase_table.take();
        }
        // 入力の受け皿も delta (`None` = 据え置き)。新しい便が持っていればそれが最新の組。
        if self.input_stage.is_none() {
            self.input_stage = older.input_stage.take();
        }
        // 「捨てろ」は一度でも要求されたら畳み込み後も残す (OR)。落とすと
        // project 切替の走行状態リセットが coalescing で消える。
        self.reset_song_scoped_state |= older.reset_song_scoped_state;
        older
    }
}

/// 1 project ぶんの audio-thread-private 状態 (`docs/plan_project_tabs.md` §3.1)。
/// `OpenProject` で off-thread に丸ごと確保され、[`ProjectDelivery`] で RT へ渡る。
pub struct ProjectRt {
    pub key: ProjectKey,
    /// この project の共有面 (transport / master_gain / renderer)。
    pub shared: Arc<ProjectShared>,
    /// `AudioBridge` の slot index (claim 時に確定)。
    pub telemetry_slot: usize,
    /// 今書いている伸びる telemetry 面 (bundle 由来。まだ届いていなければ `None` = publish しない)。
    pub plane: Option<Arc<TelemetryPlane>>,
    /// per-track scratch (曲の本数ぶん、`RtBundle::scratch_growth` で伸びる)。The audio
    /// loop indexes into this with the current Song's track index — no
    /// resize, no allocation in the RT path.
    pub scratch: Vec<TrackScratch>,
    /// Whether the transport was rolling on the previous buffer. Used to
    /// detect Play/Stop transitions and reset the playhead / queue
    /// note-offs cleanly.
    pub playing: bool,
    /// 数えている count-in。
    pub count_in: CountIn,
    /// [`Self::begin_buffer`] が transport 要求を消費する**前**の `playing`
    /// (r.md #87: 「停止中に撃ったか」の判定に要る)。
    was_playing: bool,
    /// Phase 5 Step 5.2 (`docs/plan_automation.md` §10): accumulated
    /// beat-domain playhead。 buffer 頭の拍とテンポは変調の刻み (`ModTickRunner::mark_at`。進め方は
    /// `common::mod_graph::next_mark`、テンポカーブ + テンポの変調) が解く。 Play edge / SeekTo IPC では
    /// tempo map で逆算する。
    pub playhead_beats: f64,
    /// Phase 5 Step 5.2: 前 buffer 末の sample-domain playhead。 次 buffer 頭
    /// で `shared.playhead != last_known_playhead` のとき seek が発生したと
    /// 判定し、 `playhead_beats` を再初期化する。 初期値 `u64::MAX` は
    /// 「未確定」 (= 最初の buffer は必ず seek 扱いで初期化される)。
    pub last_known_playhead: u64,
    /// 直近の buffer の sample rate (`0` = まだ描いていない)。bundle の差し替え ([`Self::install_bundle`]) で
    /// テンポの写像が替わったとき、再生位置を引き直すのに使う (r.md #147)。
    last_sample_rate: u32,
    /// メトロノームの状態 (`crate::metronome`)。
    pub metronome: Metronome,
    /// SPSC carrying freshly off-thread-built [`RtBundle`]s from the receive
    /// loop to the audio thread. The audio thread `pop`s the newest
    /// (wait-free, no alloc — the value moves out of the pre-allocated ring
    /// slot) and swaps it into the cached fields below.
    pub bundle_rx: rtrb::Consumer<RtBundle>,
    /// SPSC to ship superseded bundles back to the receive loop for disposal.
    /// The audio thread `push`es the old snapshot here (wait-free, no alloc)
    /// when it swaps in a newer one; the receive loop `pop`s and drops them,
    /// so `Drop` (free / unmap) runs off the audio thread.
    pub bundle_recycle_tx: rtrb::Producer<RtBundle>,
    /// r.md #40: off-thread が確保した stretch engine の受け口。 毎 buffer
    /// (renderer snapshot を load する前に) drain して `TrackScratch` に移す。
    pub stretch_pool_rx: rtrb::Consumer<StretchPoolDelivery>,
    /// 空にした配送便を off-thread へ返す口 (RT で `Vec` を drop しないため)。
    pub stretch_pool_recycle_tx: rtrb::Producer<StretchPoolDelivery>,
    /// Cached schedule (installed from the newest bundle; 値のみ更新では
    /// 据え置き)。DelayLine / FollowerSlot の走行状態を内包する。
    pub cached_schedule: Schedule,
    /// Last installed `Arc<Song>`.
    pub cached_song: Option<Arc<Song>>,
    /// `cached_song` と同じ便で届いた索引と曲の範囲。
    pub song_index: Arc<SongIndex>,
    pub song_bounds: SongBounds,
    /// (A10 r.md #8) cached_song の SongTempo curve を積分した beat↔sample map。
    /// seek / loop-wrap で playhead を sample→beat に戻すとき、 constant-bpm 線形推定
    /// でなくこの map で tempo automation を honor する。 lookup は O(log n)・
    /// alloc/lock 無で RT 安全。
    pub tempo_map: Arc<common::tempo_map::TempoMap>,
    /// RT が使う plugin_refs snapshot (bundle 由来 Arc clone)。
    pub plugin_refs: Arc<PluginRefs>,
    /// MIDI Capture の試聴シーケンス (bundle 由来 Arc clone)。
    pub preview_sequence: Option<Arc<crate::sampler::PreviewSequence>>,
    /// 再生ループの状態 (bundle 由来)。
    pub loop_region: common::model::LoopRegion,
    /// 録音中の lane (bundle 由来)。
    pub recording_lanes: Arc<RecordingLanes>,
    /// r.md #157: 再生中のコードの試聴の計画 (bundle 由来)。
    pub chord_audition: Arc<crate::chord_audition::ChordAuditionPlan>,
    /// audio clip renderer (bundle 由来)。worker へは dispatch の間だけポインタで貸す。
    pub audio_clip_renderer: Arc<AudioClipRenderer>,
    /// device scope の対象 (bundle 由来)。
    pub device_scope_watch: [u64; MAX_DEVICE_SCOPES],
    /// r.md #87: クリップランチャーの走行状態 (行ごとの予約 / フォローアクション /
    /// 供給元)。**`Song` には書き戻さない** — 詳細は
    /// [`crate::launcher::LauncherRuntime`] の doc。事前確保のみで RT で伸びない。
    pub launcher: crate::launcher::LauncherRuntime,
    /// docs/plan_modulation.md §5 / r.md #89: 使い回しの変調値面
    /// (**`ModSource::id` キー**)。dispatch の前に
    /// [`crate::mod_tick::ModTickRunner::run_buffer`] で満たし (= follower は前 buffer の
    /// envelope、generator はこの刻みの song 位置から算出)、audio worker へ
    /// 渡して volume / pan / plugin param の `mod_routings` を変調する。
    /// buffer をまたいで再利用する (warm 後は確保が起きない)。
    pub mod_tick: crate::mod_tick::ModTickRunner,
    /// r.md #89: `Schedule` と plan の対応表 (bundle 由来、`FollowerMaps`)。plan / schedule の
    /// どちらかが変わった便に同梱されて届く (刻みごとの線形探索を避けるための表)。
    pub follower_maps: FollowerMaps,
    /// r.md #129: master のフェーダー後 Limiter の状態 (先読みリングは `new` で 1 回だけ確保)。
    /// live 用の 1 個 — 書き出しは `export` が毎回新品を作る。同じタブで別ファイルを開いたら
    /// `install_bundle` が reset する (§18-M)。
    pub master_limiter: MasterLimiterState,
    /// 描き溜め (計画と消費、`engine::pipeline`)。
    pub pipe: Pipeline,
    /// r.md #156: デバイス入力の受け皿 (bundle 由来)。毎 buffer、描画の前に写す。
    pub input_stage: InputStage,
    /// r.md #156: オーディオ入力の録音の、描画側の状態 (どの block から / まで取り込むか)。
    pub take: TakeDrive,
    /// 回の頭で聞こえている曲の位置 (秒) と、1 小節の拍の数。数え始める前と止まっている間は `None`。
    heard_at: Option<(f64, f64)>,
}

/// [`ProjectRt::play`] に渡す、デバイス側が所有する資源。
pub struct DeviceCtx<'a> {
    /// `Arc` で渡すのは、project が、流したブロックが終わるまでその rig を持ち続けるため。
    pub worker: Option<&'a Arc<WorkerRig>>,
    /// 使い終わった rig を off-thread へ返す口。
    pub device_recycle: &'a mut rtrb::Producer<DeviceBundle>,
    /// この project が Global Sampler の録音源に縛られているときだけ `Some`。
    pub sampler: Option<&'a SamplerRig>,
    pub sampler_rt: &'a mut SamplerRt,
    /// この project が scope (マスターメーター) の対象のときだけ `Some`。
    pub scope: Option<&'a common::scope_bridge::ScopeBridgeHandle>,
    /// r.md #129: device scope (EQ Par のスペクトラム) の書き先。scope の対象の project だけ `Some`。
    pub device_scope: Option<DeviceScopeCtx<'a>>,
    /// 先読みするか (環境設定)。
    pub render_ahead: bool,
    /// デバイスの回数 (今計画して今出すブロックの `due`)。
    pub tick: u32,
    /// 今出すブロックの完成を待つ締め切りと、寝る前に回ってよい時間。
    pub deadline: std::time::Instant,
    pub spin: std::time::Duration,
    /// r.md #156: この描画ブロックのデバイスの入出力 (入力 ch の音・出ていく時点・レイテンシ、
    /// `crate::device::input`)。入力をトラックへ流すのは「聴き方」の側 — 書き出しには渡らない。
    pub io: crate::device::input::DeviceIo<'a>,
}

/// 同じ `Arc` か (両方無いのも同じ)。
pub(crate) fn same_arc<T>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
    a.map(Arc::as_ptr) == b.map(Arc::as_ptr)
}

/// r.md #129 §11.2: device scope の書き先と、slot の見出し表 (`DeviceRt` が持つ)。見出しの書き手は
/// scope project の render だけなので、`(project, device id)` が表と違う slot だけを書き換える。
pub struct DeviceScopeCtx<'a> {
    pub bridge: &'a DeviceScopeBridgeHandle,
    pub headers: &'a mut [(ProjectKey, u64); MAX_DEVICE_SCOPES],
}

impl ProjectRt {
    pub fn new(
        max_frames: usize,
        shared: Arc<ProjectShared>,
        bundle_rx: rtrb::Consumer<RtBundle>,
        bundle_recycle_tx: rtrb::Producer<RtBundle>,
        stretch_pool_rx: rtrb::Consumer<StretchPoolDelivery>,
        stretch_pool_recycle_tx: rtrb::Producer<StretchPoolDelivery>,
    ) -> Self {
        // **空から始める** — 実際に要る本数は song と同じ便 (`RtBundle::scratch_growth`) で、
        // 伸ばした後の総本数ぶんの容量を持った Vec ごと届く。
        let scratch = Vec::new();
        // off-thread で作るので共有面のミラーを読んでよい (RT に来てからは load しない)。
        let audio_clip_renderer = shared.audio_clip_renderer.load_full(); // arch-lint: allow-arcswap-load (off-RT: RT へ渡す前に組む)
        Self {
            key: shared.key,
            telemetry_slot: shared.telemetry_slot,
            plane: None,
            shared,
            stretch_pool_rx,
            stretch_pool_recycle_tx,
            scratch,
            playing: false,
            count_in: CountIn::default(),
            was_playing: false,
            playhead_beats: 0.0,
            last_known_playhead: u64::MAX,
            last_sample_rate: 0,
            metronome: Metronome::default(),
            bundle_rx,
            bundle_recycle_tx,
            cached_schedule: Schedule::empty(),
            cached_song: None,
            song_index: Arc::default(),
            song_bounds: SongBounds::default(),
            // 初期は default song (= constant 120bpm)。 seek/loop-wrap は線形に縮退。
            tempo_map: Arc::new(common::tempo_map::TempoMap::from_song(&Song::default())),
            plugin_refs: Arc::new(HashMap::new()),
            preview_sequence: None,
            loop_region: common::model::LoopRegion::default(),
            recording_lanes: Arc::new(RecordingLanes::new()),
            chord_audition: Arc::default(),
            audio_clip_renderer,
            device_scope_watch: [0; MAX_DEVICE_SCOPES],
            launcher: crate::launcher::LauncherRuntime::new(),
            mod_tick: crate::mod_tick::ModTickRunner::new(),
            follower_maps: FollowerMaps::default(),
            master_limiter: MasterLimiterState::new(),
            pipe: Pipeline::new(max_frames),
            input_stage: InputStage::default(),
            take: TakeDrive::default(),
            heard_at: None,
        }
    }

    /// 畳み終えた便を差し込み、押し出した旧い一式を返す (呼び側が、使っているブロックの終わりを待って off-thread へ返す)。
    /// すべて move / `mem::swap` — RT 上で alloc も free も起きない。schedule が載っている (= topology 変更) ときは
    /// `adopt_state_from` で DelayLine / FollowerSlot の走行状態を旧 schedule から移送する (§5 D)。
    ///
    /// schedule / 器 / 変調の計画 / 入力の受け皿を載せた便は、流れているブロックが無いときだけ
    /// ([`Self::install_pending`])。
    fn install_bundle(&mut self, mut new: RtBundle) -> RtBundle {
        // ---- swap in the new snapshot, collecting the old for recycling ----
        let old_song = std::mem::replace(&mut self.cached_song, new.song.take());
        let old_index = std::mem::replace(&mut self.song_index, new.song_index);
        self.song_bounds = new.song_bounds;
        let old_tempo = std::mem::replace(&mut self.tempo_map, new.tempo_map);
        if new.reset_song_scoped_state {
            // 別の曲の id は別のソースなので、位相を引き継がない。
            self.mod_tick.request_locate();
        } else {
            self.reanchor_after_tempo_change(&old_tempo);
        }
        let old_refs = std::mem::replace(&mut self.plugin_refs, Arc::clone(&new.plugin_refs));
        let old_preview_sequence =
            std::mem::replace(&mut self.preview_sequence, new.preview_sequence.take());
        // 旧値は `new` 側に残し、下の recycled bundle に載せる (解放は off-thread)。
        std::mem::swap(&mut self.recording_lanes, &mut new.recording_lanes);
        std::mem::swap(&mut self.chord_audition, &mut new.chord_audition);
        std::mem::swap(&mut self.audio_clip_renderer, &mut new.audio_clip_renderer);
        self.loop_region = new.loop_region;
        self.device_scope_watch = new.device_scope_watch;

        // r.md #89: plan / 位相表の差し替え。旧 RT 状態・旧器と旧表は recycle bundle に
        // 載せて off-thread で drop する (`ModRuntime` / `ModTickBuffers` は `Vec` を抱える)。
        let retired_plan = new.mod_plan.take().map(|mut d| {
            self.swap_mod_blocks(&mut d.blocks);
            self.mod_tick.install(d, self.last_known_playhead)
        });
        let retired_table = new
            .mod_phase_table
            .take()
            .and_then(|t| self.mod_tick.set_table(Some(t)));
        // follower の対応表は plan / schedule を載せた便に同梱されている。旧表は recycle へ。
        let retired_maps = new.follower_maps.take().map(|m| std::mem::replace(&mut self.follower_maps, m));

        // per-track scratch の成長便。**song と同じ便で届く**ので、この install の直後に走る render は
        // 必ず足りた状態で始まる。既存の行の走行状態を保ち、RT で確保も解放もしない
        // (`ScratchGrowth::install_into`)。押し出した Vec は recycle へ (drop は off-thread)。
        let retired_scratch = new.scratch_growth.take().map(|mut g| {
            self.pipe.swap_live(&mut g.live);
            g.install_into(&mut self.scratch, self.pipe.outs())
        });
        // 行を新しい並びへ。並びが変わる便は必ず schedule を載せている (値だけの便は、流れているブロックが行を使っている間も来る)。
        if new.reset_song_scoped_state {
            // 別の曲の id は別のトラックなので、引き継がない。鳴らしていた plugin は、差し替えの前に降りている。
            self.scratch.iter_mut().for_each(crate::track_rows::forget);
            self.pipe.forget_played();
        } else if new.schedule.is_some() {
            // この曲のための stretch engine は、新しい並びの位置宛てにもう届いている。数を並べ替えに使うので、先に取り込む。
            self.refresh_stretch_pools();
            if let Some(song) = self.cached_song.as_deref() {
                crate::track_rows::follow_tracks(&mut self.scratch, &old_index, song, &self.song_index);
            }
        } else {
            debug_assert!(old_index.track_rows().eq(self.song_index.track_rows()), "並びの変わる便は schedule を載せる");
        }
        // r.md #157: 試聴トラックが替わったら、前の試聴トラックで鳴っている和音を止める (旧計画は swap で `new` 側に居る)。
        if new.chord_audition.track_id != self.chord_audition.track_id
            && let Some(at) = new.chord_audition.track_id.and_then(|id| self.song_index.track_pos(id))
            && let Some(row) = self.scratch.get_mut(at)
        {
            row.chord_audition.release_all();
        }
        // ランチャーの行の器 / 伸びる telemetry 面。旧器・旧面は recycle へ。
        new.launcher_growth = new.launcher_growth.take().map(|mut g| {
            self.swap_launcher_blocks(&mut g.blocks);
            self.launcher.install_growth(g)
        });
        if let Some(plane) = new.plane.take() {
            new.plane = self.plane.replace(plane);
        }
        // r.md #156: 入力の受け皿と進行中の録音。押し出した物は recycle へ (解放は off-thread)。
        let retired_stage = new.input_stage.take().map(|s| std::mem::replace(&mut self.input_stage, s));
        let retired_take = self.take.install(new.audio_take.take());

        let mut old_schedule: Option<Schedule> = None;
        if let Some(mut sched) = new.schedule.take() {
            if new.reset_song_scoped_state {
                // 別 project。移送キー (track_id / ModSource::id) は Song
                // スコープの名前なので、引き継ぐと **別物同士が一致**して前
                // project の PDC リング音声 / follower envelope が新 project の
                // 頭に混ざる。新 schedule は compile 直後でゼロ初期化済みなので、
                // 移送を **やらない** ことがそのままリセットになる。
                // r.md #129 §18-M: master Limiter の先読みリングも前 project の音を持っている
                // (schedule の外で生き続ける)。192kHz 換算のリングを 0 で埋めるだけで確保しない。
                self.master_limiter.reset();
            } else {
                // §5 D: 走行状態 (PDC ring / follower env) を stable key で移送。
                sched.adopt_state_from(&mut self.cached_schedule);
            }
            let old = std::mem::replace(&mut self.cached_schedule, sched);
            let (before, now) = (&old.track_programs, &self.cached_schedule.track_programs);
            crate::mixer::retire_disabled_rows(&mut self.scratch, (before, &old_index), (now, &self.song_index));
            self.swap_meter_bufs();
            old_schedule = Some(old);
        }

        // Recycle the superseded snapshot off the audio thread. The very first
        // install has no prior song and only tiny defaults (empty schedule /
        // default tempo map / empty map Arc), so this is a one-time trivial
        // drop at stream startup, not a steady-state RT free. If the recycle
        // ring is somehow full (a burst the receive loop hasn't drained — not
        // reachable with human-paced edits given the ring size), drop here as
        // a last resort rather than leak.
        RtBundle {
            song: old_song,
            song_index: old_index,
            song_bounds: SongBounds::default(),
            tempo_map: old_tempo,
            schedule: old_schedule,
            reset_song_scoped_state: false,
            scratch_growth: retired_scratch,
            launcher_growth: new.launcher_growth.take(),
            plane: new.plane.take(),
            follower_maps: retired_maps,
            plugin_refs: old_refs,
            preview_sequence: old_preview_sequence,
            loop_region: new.loop_region,
            recording_lanes: new.recording_lanes,
            chord_audition: new.chord_audition,
            audio_clip_renderer: new.audio_clip_renderer,
            device_scope_watch: new.device_scope_watch,
            mod_plan: retired_plan,
            mod_phase_table: retired_table,
            input_stage: retired_stage,
            audio_take: retired_take,
        }
    }

    /// r.md #147: テンポの写像が替わったら、**拍を連続のまま**再生位置 (sample) を新しい写像で引き直す
    /// (`.claude/herdr/p4e_tempo_anchor_decision.md` — head の (曲位置, 拍) はいつも今の写像の上)。
    ///
    /// 描画は拍で進む (`playhead_beats` は刻みが前の拍から積むので連続する) が、sample の再生位置は
    /// 据え置きだと、新しい写像で読んだとき別の拍を指す。すると GUI の再生位置・ループの端・曲末の判定
    /// (どれも sample で引く) が実際に鳴っている拍からずれていた。テンポが変わっていなければ何もしない。
    /// seek が待っている (`shared.playhead` が前 buffer 末と違う) ときも何もしない — 行き先は新しい
    /// 写像で決められた位置で、seek 検出がそこから拍を引く。
    fn reanchor_after_tempo_change(&mut self, old: &common::tempo_map::TempoMap) {
        let sr = self.last_sample_rate;
        let p = self.shared.playhead.load(Ordering::Acquire);
        if sr == 0 || p != self.last_known_playhead {
            return;
        }
        // 拍は描画が進めた値 (= 前 buffer 末の拍) をそのまま使う。古い写像で sample から引き直すと、
        // 刻みの積分と表の積分の差のぶん拍が動き、ノートが欠けたり二度鳴ったりし得る。
        let beat = self.playhead_beats;
        let moved = self.tempo_map.beat_to_samples(beat, sr);
        if moved == old.beat_to_samples(beat, sr) {
            return;
        }
        self.shared.playhead.store(moved, Ordering::Release);
        self.last_known_playhead = moved;
        self.pipe.tempo_changed(p, moved);
        // 刻みの連番 (sample 由来) が跳ぶので、次の buffer で今の拍から張り直す。ランチャーの拍は
        // 動かさない (拍は連続している)。
        self.mod_tick.request_locate();
    }

    /// r.md #89: 変調の位相と transport を `sample` 位置で張り直す
    /// (シーク / ループ折返し / 再生開始)。song が無ければ何もしない。
    ///
    /// **`self.playhead_beats` は呼ぶ前に tempo map で同期しておくこと** —
    /// 刻み境界へ丸めた拍をここで求める起点になる。
    fn locate_mod(&mut self, song: Option<&Song>, sample: u64, sample_rate: u32) {
        if let Some(s) = song {
            self.mod_tick
                .locate(s, &self.song_index, sample, self.playhead_beats, sample_rate);
        }
    }

    /// メーター面を空にする (park の直前 = 再生も録音もしていないので publish を止める)。無いと GUI は
    /// 最後の値を読み続け、止まったメーターが点いたまま凍る。
    pub fn clear_meters(&self, slot: &ProjectTelemetry) {
        slot.set_master_limiter_gr_db(0.0);
        if let Some(plane) = self.plane.as_deref() {
            plane.clear_meters();
        }
    }

    /// r.md #89: buffer 頭 `playhead` の transport (`beat` / `bpm`)。変調の走行がそこに居なければ (plan の差し替え・起動・
    /// 巻き戻しの直後)、位相と transport を張ってから読む。
    fn mod_head(&mut self, song: &Song, playhead: u64, sample_rate: u32) -> Option<common::mod_graph::PhaseMark> {
        self.mod_tick.mark_at(playhead, sample_rate).or_else(|| {
            self.locate_mod(Some(song), playhead, sample_rate);
            self.mod_tick.mark_at(playhead, sample_rate)
        })
    }

    /// r.md #40: off-thread が確保した stretch engine を `TrackScratch` へ取り込む。
    /// **`audio_clip_renderer` の snapshot を load する前**に呼ぶこと — publish 側が
    /// 「pool を push してから schedule を store」 の順で出すので、この順序を守れば
    /// 新 schedule の `engine_slot` に対応するエンジンが必ず揃っている。
    ///
    /// RT-safe: `pop` / `push` / move のみ。 `stretch_engines` は容量予約済なので
    /// `push` は再確保しない (= 走行中のエンジンを動かさずに増やせる)。 空になった
    /// 配送便は recycle ring へ返して off-thread で drop する。
    fn refresh_stretch_pools(&mut self) {
        debug_assert!(!self.pipe.open(self.lane()), "流れているブロックが使っている行を触る");
        loop {
            // **行がまだ届いていない便は pop しない。** scratch は song と同じ便で
            // 伸びる (`RtBundle::scratch_growth`) ので、pool の配送が先に着くことが
            // ある。pop してから捨てると publish 側の「配送済み」だけが進み、その
            // track のストレッチが二度と揃わない (`delivered_engines_per_track`)。
            match self.stretch_pool_rx.peek() {
                Ok(d) if d.max_track_idx().is_none_or(|i| i < self.scratch.len()) => {}
                _ => break,
            }
            let Ok(mut delivery) = self.stretch_pool_rx.pop() else { break };
            for (track_idx, engines) in &mut delivery.per_track {
                let Some(scratch) = self.scratch.get_mut(*track_idx) else { continue };
                while scratch.stretch_engines.len() < scratch.stretch_engines.capacity() {
                    let Some(engine) = engines.pop() else {
                        break;
                    };
                    scratch.stretch_engines.push(engine);
                }
            }
            // 取り込めなかったエンジン (容量超過) も配送便に残したまま返す。
            let _ = self.stretch_pool_recycle_tx.push(delivery);
        }
    }

}

mod atomic_batch;
pub use atomic_batch::{AtomicBatch, BatchGate, BatchItem};
mod device_rt;
pub use device_rt::DeviceRt;
mod transport_out;
pub use transport_out::TransportSnapshot;
mod pipeline;
pub use pipeline::{Pipeline, Played, deadline};

#[cfg(test)]
mod engine_command_tests {
    use super::*;

    fn preview(start: u64) -> EngineCommand {
        EngineCommand::SamplerPreview { start, end: start + 1 }
    }

    fn start_of(cmd: EngineCommand) -> u64 {
        match cmd {
            EngineCommand::SamplerPreview { start, .. } => start,
            other => panic!("{other:?}"),
        }
    }

    /// RT が止まっていて ring が溢れても、コマンドは捨てずに順序どおり届く (撃つ / 離すは delta)。
    /// 溜めた分は次の送信を待たずに flush (housekeeping) で流れる。
    #[test]
    fn 溢れたコマンドは順序を保って後から届く() {
        let (mut tx, mut rx) = EngineCommandSender::channel();
        let total = ENGINE_COMMAND_RING_CAP as u64 + 100;
        for i in 0..total {
            tx.send(preview(i));
        }
        let mut got: Vec<u64> = std::iter::from_fn(|| rx.pop().ok()).map(start_of).collect();
        assert_eq!(got.len(), ENGINE_COMMAND_RING_CAP, "ring に入るのは容量ぶん");
        tx.send(preview(total));
        tx.flush();
        got.extend(std::iter::from_fn(|| rx.pop().ok()).map(start_of));
        assert_eq!(got, (0..=total).collect::<Vec<_>>(), "欠けも入れ替わりも無い");
        assert!(tx.backlog.is_empty());
    }
}

/// D1 / plan §4: off-thread bundle publish → wait-free RT install →
/// off-thread recycle. Verifies the audio thread picks up the newest bundle,
/// hands the superseded one back for disposal, coalesces bursts, adopts
/// schedule state, and (under `rt-assert`) performs the install with zero
/// allocation/free on the audio thread.
#[cfg(test)]
mod bundle_install_tests {
    use super::*;
    use crate::graph::compile_schedule;
    use common::model::{Song, Track};

    // `Track { id, ..Default::default() }` は E0451 (private field) で書けない。
    // clippy はそれを知らないので、ここだけ抑制する。
    #[allow(clippy::field_reassign_with_default)]
    fn track(id: u32) -> Track {
        // Track の legacy migration fields は common に pub(crate) で閉じて
        // いるため、 default + mutate で構築する (E0451 回避)。
        let mut t = Track::default();
        t.id = id;
        t
    }

    /// PDC 用テスト fixture: 「latency 4 を報告する device」 を 1 個持つ track。
    /// 報告値は `Song` ではなく `DeviceLatencies` 側に居る (r.md #9) ので、
    /// track には device を、 表には (device_id → samples) を置く。
    const LATENT_DEVICE_ID: u64 = 20;
    const LATENT_SAMPLES: u32 = 4;

    fn latent_track(id: u32) -> Track {
        let mut t = track(id);
        t.devices = vec![common::model::Device::Plugin(common::model::PluginInstance {
            id: LATENT_DEVICE_ID,
            ..common::model::PluginInstance::with_ports(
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
        })];
        t
    }

    /// 全 bundle 共通の報告 latency 表。 `latent_track` が載せる device しか
    /// 持たないので、 その device が居ない song には何の影響も無い。
    fn test_latencies() -> crate::graph::DeviceLatencies {
        let mut lat = crate::graph::DeviceLatencies::new();
        lat.report(LATENT_DEVICE_ID, LATENT_SAMPLES, false);
        lat
    }

    fn make_bundle(song: &Arc<Song>) -> RtBundle {
        make_bundle_with_reset(song, false)
    }

    /// `reset_song_scoped_state` を明示する版 (project 切替相当)。
    fn make_bundle_with_reset(song: &Arc<Song>, reset: bool) -> RtBundle {
        make_bundle_loading(song, reset, &[])
    }

    /// `loading` = host への読み込み中の device (r.md #131、それを持つトラックは実行しない)。
    fn make_bundle_loading(song: &Arc<Song>, reset: bool, loading: &[u64]) -> RtBundle {
        let schedule = compile_schedule(
            song,
            &test_latencies(),
            &loading.iter().copied().collect(),
            48_000,
            common::protocol::RenderScope::Mix,
        )
        .unwrap();
        RtBundle {
            song: Some(Arc::clone(song)),
            song_index: Arc::new(SongIndex::build(song)),
            song_bounds: SongBounds::of(Some(song), 48_000, &common::tempo_map::TempoMap::from_song(song)),
            tempo_map: Arc::new(common::tempo_map::TempoMap::from_song(song)),
            schedule: Some(schedule),
            reset_song_scoped_state: reset,
            // 本番 (`project_ctl::publish_bundle`) と同じで、song と同じ便で
            // その曲が要る本数の scratch を運ぶ (テストは毎回全本数 = base 0、重なる行は RT が捨てる)。
            scratch_growth: Some(crate::mixer::ScratchGrowth::new(0, song.tracks.len())),
            launcher_growth: Some(crate::launcher::LauncherGrowth::for_song(song)),
            plane: None,
            follower_maps: None,
            plugin_refs: Arc::new(HashMap::new()),
            preview_sequence: None,
            loop_region: common::model::LoopRegion::default(),
            recording_lanes: Arc::new(RecordingLanes::new()),
            chord_audition: Arc::default(),
            audio_clip_renderer: Arc::new(AudioClipRenderer::empty()),
            device_scope_watch: [0; MAX_DEVICE_SCOPES],
            mod_plan: None,
            mod_phase_table: None,
            input_stage: None,
            audio_take: None,
        }
    }

    /// 値のみ更新 (schedule 無し) の bundle。
    fn value_only(song: &Arc<Song>) -> RtBundle {
        RtBundle {
            song: Some(Arc::clone(song)),
            song_index: Arc::new(SongIndex::build(song)),
            song_bounds: SongBounds::of(Some(song), 48_000, &common::tempo_map::TempoMap::from_song(song)),
            tempo_map: Arc::new(common::tempo_map::TempoMap::from_song(song)),
            schedule: None,
            reset_song_scoped_state: false,
            scratch_growth: None,
            launcher_growth: None,
            plane: None,
            follower_maps: None,
            plugin_refs: Arc::new(HashMap::new()),
            preview_sequence: None,
            loop_region: common::model::LoopRegion::default(),
            recording_lanes: Arc::new(RecordingLanes::new()),
            chord_audition: Arc::default(),
            audio_clip_renderer: Arc::new(AudioClipRenderer::empty()),
            device_scope_watch: [0; MAX_DEVICE_SCOPES],
            mod_plan: None,
            mod_phase_table: None,
            input_stage: None,
            audio_take: None,
        }
    }

    /// A `ProjectRt` plus the off-thread ends of the forward + recycle rings,
    /// so a test can publish bundles and inspect what got recycled.
    fn harness() -> (
        ProjectRt,
        rtrb::Producer<RtBundle>,
        rtrb::Consumer<RtBundle>,
    ) {
        let shared = Arc::new(ProjectShared::new(ProjectKey(1), 0));
        let (bundle_tx, bundle_rx) = rtrb::RingBuffer::new(8);
        let (recycle_tx, recycle_rx) = rtrb::RingBuffer::new(8);
        let (pool_tx, pool_rx) = rtrb::RingBuffer::<StretchPoolDelivery>::new(4);
        let (pool_recycle_tx, pool_recycle_rx) = rtrb::RingBuffer::<StretchPoolDelivery>::new(4);
        drop(pool_tx);
        drop(pool_recycle_rx);
        let local = ProjectRt::new(
            common::process_data::MAX_FRAMES,
            shared,
            bundle_rx,
            recycle_tx,
            pool_rx,
            pool_recycle_tx,
        );
        (local, bundle_tx, recycle_rx)
    }

    #[test]
    fn refresh_installs_published_bundle_and_recycles_the_old() {
        let (mut local, mut bundle_tx, mut recycle_rx) = harness();

        let mut s1 = Song::default();
        s1.tracks.push(track(1));
        s1.tracks.push(track(2));
        let s1 = Arc::new(s1);
        bundle_tx.push(make_bundle(&s1)).unwrap();

        local.refresh_bundle();
        assert!(
            local.cached_song.as_ref().is_some_and(|s| Arc::ptr_eq(s, &s1)),
            "first publish installs its song"
        );
        // First install recycles only trivial defaults (no prior song).
        let first = recycle_rx.pop().expect("first install ships back the defaults");
        assert!(first.song.is_none());

        let mut s2 = Song::default();
        s2.tracks.push(track(7));
        let s2 = Arc::new(s2);
        bundle_tx.push(make_bundle(&s2)).unwrap();

        local.refresh_bundle();
        assert!(
            local.cached_song.as_ref().is_some_and(|s| Arc::ptr_eq(s, &s2)),
            "second publish installs its song"
        );
        // The superseded snapshot (s1) is handed back for off-thread disposal.
        let recycled = recycle_rx.pop().expect("old bundle recycled off-thread");
        assert!(recycled.song.as_ref().is_some_and(|s| Arc::ptr_eq(s, &s1)));
    }

    #[test]
    fn refresh_coalesces_a_burst_to_newest() {
        let (mut local, mut bundle_tx, mut recycle_rx) = harness();
        let songs: Vec<Arc<Song>> = (0..3)
            .map(|i| {
                let mut s = Song::default();
                s.tracks.push(track(i + 1));
                Arc::new(s)
            })
            .collect();
        for s in &songs {
            bundle_tx.push(make_bundle(s)).unwrap();
        }
        // One refresh drains all three: installs the last, recycles the two it
        // skipped past + the initial defaults.
        local.refresh_bundle();
        assert!(
            local
                .cached_song
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &songs[2]))
        );
        let mut recycled = 0;
        while recycle_rx.pop().is_ok() {
            recycled += 1;
        }
        assert_eq!(
            recycled, 3,
            "two skipped bundles + the initial defaults are recycled off-thread"
        );
    }

    /// §5 D: 値のみ更新 (schedule = None) は song を差し替えつつ現行 schedule
    /// (走行状態込み) を据え置く。
    #[test]
    fn value_only_bundle_keeps_current_schedule() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();

        let mut s1 = Song::default();
        s1.tracks.push(track(1));
        s1.tracks.push(track(2));
        let s1 = Arc::new(s1);
        bundle_tx.push(make_bundle(&s1)).unwrap();
        local.refresh_bundle();
        let node_count = local.cached_schedule.nodes.len();
        assert!(node_count > 0);

        // 値のみ更新: schedule を載せない。
        let mut s2 = (*s1).clone();
        s2.tracks[0].volume = 0.5;
        let s2 = Arc::new(s2);
        bundle_tx.push(value_only(&s2)).unwrap();
        local.refresh_bundle();
        assert!(
            local.cached_song.as_ref().is_some_and(|s| Arc::ptr_eq(s, &s2)),
            "song must follow the value-only bundle"
        );
        assert_eq!(
            local.cached_schedule.nodes.len(),
            node_count,
            "schedule must be kept (not recompiled / not emptied)"
        );
    }

    /// coalescing の畳み込み規約: topology 更新 (LoadSong) の直後に値のみ
    /// 更新 (`OpenPluginShmem` / `SetTrackMuted` 等) が同一バッファ周期で
    /// 積まれても、compile 済み schedule を落とさない。
    ///
    /// 回帰元: 曲を開くと LoadSong の 1〜2ms 後に `OpenPluginShmem` が届き、
    /// RT が「最新だけ残す」coalescing で LoadSong の schedule を捨てて
    /// **起動時 default song (1 track) の schedule を使い続け**、先頭 track
    /// しか鳴らなくなっていた (値のみ更新を 1 回起こすと LoadSong が単独で
    /// 届いて直る、という紛らわしい症状)。
    #[test]
    fn coalescing_keeps_the_schedule_of_a_superseded_topology_bundle() {
        let (mut local, mut bundle_tx, mut recycle_rx) = harness();

        // 起動時 default 相当: 1 track の song で schedule を install。
        let mut boot = Song::default();
        boot.tracks.push(track(1));
        let boot = Arc::new(boot);
        bundle_tx.push(make_bundle(&boot)).unwrap();
        local.refresh_bundle();
        let boot_nodes = local.cached_schedule.nodes.len();

        // 曲を開く: LoadSong (schedule 有り) → 直後に OpenPluginShmem 相当の
        // 値のみ更新 (schedule = None)。RT は両方を 1 回の refresh で拾う。
        let mut opened = Song::default();
        for i in 1..=4 {
            opened.tracks.push(track(i));
        }
        let opened = Arc::new(opened);
        bundle_tx.push(make_bundle(&opened)).unwrap();
        bundle_tx.push(value_only(&opened)).unwrap();
        local.refresh_bundle();

        assert!(
            local
                .cached_song
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &opened)),
            "song は最新 (値のみ更新) が勝つ"
        );
        assert!(
            local.cached_schedule.nodes.len() > boot_nodes,
            "飛ばした topology bundle の schedule が畳み込まれ、開いた曲の \
             4 track 分の node が入っていること (捨てられると起動時 1 track \
             の schedule のままになる)"
        );
        while recycle_rx.pop().is_ok() {}
    }

    /// 畳み込みは「無い delta を引き継ぐ」だけで、新しい方が delta を持つ
    /// ときは新しい方が勝つ (LoadSong 2 連発で古い schedule が復活しない)。
    #[test]
    fn coalescing_prefers_the_newest_schedule_when_both_carry_one() {
        let (mut local, mut bundle_tx, mut recycle_rx) = harness();

        let mut s1 = Song::default();
        s1.tracks.push(track(1));
        let s1 = Arc::new(s1);
        let mut s2 = Song::default();
        for i in 1..=3 {
            s2.tracks.push(track(i));
        }
        let s2 = Arc::new(s2);

        bundle_tx.push(make_bundle(&s1)).unwrap();
        bundle_tx.push(make_bundle(&s2)).unwrap();
        local.refresh_bundle();

        assert_eq!(
            local.cached_schedule.track_programs.len(),
            3,
            "新しい topology bundle の schedule が勝つ"
        );
        while recycle_rx.pop().is_ok() {}
    }

    /// §5 D: topology 更新 (schedule = Some) は DelayLine の走行状態を
    /// stable key で移送する。
    #[test]
    fn topology_bundle_adopts_delay_line_state() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();

        // 2 track、片方に latency → 補償 DelayLine が 1 本出る song。
        let mut s1 = Song::default();
        s1.tracks.push(track(1));
        s1.tracks.push(latent_track(2));
        let s1 = Arc::new(s1);
        bundle_tx.push(make_bundle(&s1)).unwrap();
        local.refresh_bundle();
        assert_eq!(local.cached_schedule.delay_lines.len(), 1);

        // 走行状態を作る: ring に非ゼロを流し込む。
        {
            let line = &mut local.cached_schedule.delay_lines[0];
            let mut l = [1.0f32, 2.0, 3.0];
            let mut r = [4.0f32, 5.0, 6.0];
            line.step_in_place(&mut l, &mut r);
        }

        // 同一 topology の再 compile (LoadSong 相当) を publish。
        bundle_tx.push(make_bundle(&s1)).unwrap();
        local.refresh_bundle();

        // 新 schedule の line が旧状態を引き継いでいる: さらに 3 sample 流すと
        // 遅延 4 の ring から最初に注入した値が出てくる (リセットなら 0)。
        let line = &mut local.cached_schedule.delay_lines[0];
        let mut l = [0.0f32; 3];
        let mut r = [0.0f32; 3];
        line.step_in_place(&mut l, &mut r);
        assert_eq!(l[1], 1.0, "adopted ring must carry the pre-swap history");
        assert_eq!(l[2], 2.0);
    }

    /// 別プロジェクトの読み込み (`reset_song_scoped_state`) では走行状態を
    /// **引き継がない**。移送キー (`DelayKey::MixSrc{track_id}` /
    /// `ModSource::id`) は Song スコープの名前なので、project を跨ぐと別物
    /// 同士が一致し、前 project の PDC リングに残った音声が新 project の頭に
    /// 混ざる。
    #[test]
    fn project_switch_bundle_does_not_adopt_running_state() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();

        let mut s1 = Song::default();
        s1.tracks.push(track(1));
        s1.tracks.push(latent_track(2));
        let s1 = Arc::new(s1);
        bundle_tx.push(make_bundle(&s1)).unwrap();
        local.refresh_bundle();
        assert_eq!(local.cached_schedule.delay_lines.len(), 1);

        // 前 project の走行状態を作る。
        {
            let line = &mut local.cached_schedule.delay_lines[0];
            let mut l = [1.0f32, 2.0, 3.0];
            let mut r = [4.0f32, 5.0, 6.0];
            line.step_in_place(&mut l, &mut r);
        }
        // 別 project の LoadSong 相当。
        bundle_tx.push(make_bundle_with_reset(&s1, true)).unwrap();
        local.refresh_bundle();

        let line = &mut local.cached_schedule.delay_lines[0];
        let mut l = [0.0f32; 3];
        let mut r = [0.0f32; 3];
        line.step_in_place(&mut l, &mut r);
        assert_eq!(
            [l[0], l[1], l[2]],
            [0.0, 0.0, 0.0],
            "project 切替では前 project の PDC ring を引き継がない"
        );
    }

    /// `reset_song_scoped_state` は delta なので、coalescing で捨ててはいけない
    /// (捨てると project 切替のリセット要求が消える)。
    #[test]
    fn coalescing_keeps_the_project_switch_reset_request() {
        let (mut local, mut bundle_tx, mut recycle_rx) = harness();

        let mut s1 = Song::default();
        s1.tracks.push(track(1));
        s1.tracks.push(latent_track(2));
        let s1 = Arc::new(s1);
        bundle_tx.push(make_bundle(&s1)).unwrap();
        local.refresh_bundle();
        {
            let line = &mut local.cached_schedule.delay_lines[0];
            let mut l = [1.0f32, 2.0, 3.0];
            let mut r = [4.0f32, 5.0, 6.0];
            line.step_in_place(&mut l, &mut r);
        }

        // project 切替の LoadSong の直後に値のみ更新 (OpenPluginShmem 相当) が
        // 同一バッファ周期で積まれる — 実際に曲を開くと必ず起きる並び。
        bundle_tx.push(make_bundle_with_reset(&s1, true)).unwrap();
        bundle_tx.push(value_only(&s1)).unwrap();
        local.refresh_bundle();

        let line = &mut local.cached_schedule.delay_lines[0];
        let mut l = [0.0f32; 3];
        let mut r = [0.0f32; 3];
        line.step_in_place(&mut l, &mut r);
        assert_eq!(
            [l[0], l[1], l[2]],
            [0.0, 0.0, 0.0],
            "畳み込みでリセット要求が落ちてはいけない"
        );
        while recycle_rx.pop().is_ok() {}
    }

    /// Proof of the D1 invariant: a steady-state install allocates and frees
    /// nothing on the audio thread. Requires the `rt-assert` allocator hook.
    #[cfg(feature = "rt-assert")]
    #[test]
    fn refresh_bundle_does_not_allocate_on_the_audio_thread() {
        use crate::chord_audition::{ChordAuditionPlan, drain_release, emit};
        use common::model::{Chord, ChordEvent, ChordKind, Voicing};
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        // r.md #157: 再生中のコードの試聴の計画も同じ便で差し替わる (計画は off-thread で組む)。
        let audition = |song: &Arc<Song>, mut b: RtBundle| {
            b.chord_audition = Arc::new(ChordAuditionPlan::build(Some(song), Some(1), Voicing::Basic));
            b
        };
        let chord = ChordEvent::new(0.0, 8.0, Chord::new(0, ChordKind::Major));

        let mut s1 = Song::default();
        s1.tracks.push(track(1));
        s1.place_chord(chord.clone());
        let s1 = Arc::new(s1);
        bundle_tx.push(audition(&s1, make_bundle(&s1))).unwrap();
        local.refresh_bundle(); // warm up (first install)
        let mut bus = Vec::with_capacity(common::process_data::MAX_EVENTS);
        let plan = Arc::clone(&local.chord_audition);
        emit(&plan, &mut local.scratch[0].chord_audition, 0.0, 24_000.0, 512, 0, &mut bus);
        assert_eq!(bus.len(), 4, "前提: 試聴トラックで和音が鳴っている");

        // 前にトラックを挿す (試聴トラックは行 1 へ移り、鳴っている状態も移る)。
        let mut s2 = Song::default();
        s2.tracks.push(track(2));
        s2.tracks.push(track(1));
        s2.place_chord(chord);
        let s2 = Arc::new(s2);
        bundle_tx.push(audition(&s2, make_bundle(&s2))).unwrap();
        // 値のみ更新を重ねて coalescing の畳み込み (`supersede`) も同じ
        // install で通す (畳み込みは move / Vec ポインタ swap のみ)。
        bundle_tx.push(audition(&s2, value_only(&s2))).unwrap();

        // Steady-state install: pop the newest, adopt + swap the cached
        // fields, push the old to the recycle ring — all wait-free, no alloc,
        // no free.
        assert_no_alloc::assert_no_alloc(|| {
            local.refresh_bundle();
        });

        // 試聴を外す (移った行の和音を止める予約) → 次の buffer の頭で Off、試聴の発音も確保しない。
        bundle_tx.push(value_only(&s2)).unwrap();
        let plan = Arc::clone(&local.chord_audition);
        bus.clear();
        assert_no_alloc::assert_no_alloc(|| {
            emit(&plan, &mut local.scratch[1].chord_audition, 512.0 / 24_000.0, 24_000.0, 512, 0, &mut bus);
            local.refresh_bundle();
            drain_release(&mut local.scratch[1].chord_audition, &mut bus);
        });
        assert_eq!(bus.len(), 4, "移った行で鳴り続け (On なし)、外したら Off を出す: {bus:?}");
    }

    /// r.md #131: 無効にしたトラックの行は誰も書かない (手も op も無い) ので、差し込んだ後に最初に描くときに
    /// 1 回だけ無音にする — メーター / Global Sampler が前の音を読み続けない。有効な行は触らない。差し込みの瞬間は
    /// 触らない (聞こえるのを待っているブロックが、前の並びの音をまだ持っている)。
    /// 発音台帳も捨てる (plugin は host から降りるので、有効に戻したときに跨いでいる note を追い直す)。
    #[test]
    fn 無効にしたトラックの行は次に描くとき無音になる() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        let mut song = Song { tracks: vec![track(1), track(2)], ..Song::default() };
        bundle_tx.push(make_bundle(&Arc::new(song.clone()))).unwrap();
        local.refresh_bundle();
        for s in &mut local.scratch {
            s.state.active_notes.note_on(1, 1, 60, 0);
        }
        let slots = local.pipe.outs().count();
        (0..slots).for_each(|i| local.silence_idle_rows(i));
        for o in local.pipe.outs().flatten() {
            o.track_l.fill(0.5);
            o.pre_fx_r.fill(0.25);
            o.pre_fader_l.fill(0.125);
            o.peak_l = 0.5;
        }

        song.set_tracks_enabled(&[1], false);
        bundle_tx.push(make_bundle(&Arc::new(song))).unwrap();
        local.refresh_bundle();

        let (off, on) = (&local.scratch[0], &local.scratch[1]);
        assert!(off.state.active_notes.is_empty(), "無効にした行の台帳は空");
        assert_eq!(on.state.active_notes.len(), 1, "有効な行の台帳は触らない");
        assert!(local.pipe.outs().all(|outs| outs[0].peak_l == 0.5), "描き直すまでは残す");
        (0..slots).for_each(|i| local.silence_idle_rows(i));
        for outs in local.pipe.outs() {
            let (off, on) = (&outs[0], &outs[1]);
            assert!(off.track_l.iter().chain(&off.pre_fx_r).chain(&off.pre_fader_l).all(|&x| x == 0.0));
            assert_eq!(off.peak_l, 0.0);
            assert!(on.track_l.iter().all(|&x| x == 0.5), "有効な行は触らない");
            assert_eq!(on.peak_l, 0.5);
        }
    }

    /// r.md #131: 読み込み待ちで実行から外れた行は、**載ったままの plugin** (楽器) の voice が止まった時間の
    /// まま凍る。戻ったときに外れる前から鳴っていた音を必ず止める — 外れている間に来るはずだった note-off は
    /// 二度と出ないので、止めないと鳴りっぱなしになる。停止が同じ buffer に届いても (差し込みが transport
    /// より先)、読み込みの後の再生開始をまたいでも、止める予約は捨てない。
    #[test]
    fn 実行から外れた行で鳴っていた音は戻ったときに止める() {
        let ports = common::port_config::PortConfig { has_note_input: true, has_audio_output: true, ..Default::default() };
        let synth = common::model::PluginInstance::with_ports("test.synth".into(), common::plugin_format::PluginFormat::Clap, ports);
        let mut first = latent_track(1);
        first.devices.push(common::model::Device::Plugin(common::model::PluginInstance { id: 21, ..synth }));
        let song = Arc::new(Song { tracks: vec![first, track(2)], ..Song::default() });
        let mut reversed = (*song).clone();
        reversed.tracks.reverse();
        let reversed = Arc::new(reversed);
        let row = |local: &ProjectRt, id: u32| local.song_index.track_pos(id).expect("行");
        fn heard_by_synth(local: &mut ProjectRt) -> &mut crate::graph::voices::VoiceTable {
            let mut inputs = local.cached_schedule.track_programs.iter_mut().flat_map(|p| &mut p.note_inputs);
            &mut inputs.find(|i| i.voices.device_id == 21).expect("楽器").voices
        }
        // 外れるのと同じ便で、トラックの並びも変わりうる。
        for (with_stop, after) in [(false, &song), (true, &song), (false, &reversed), (true, &reversed)] {
            let (mut local, mut bundle_tx, _recycle_rx) = harness();
            bundle_tx.push(make_bundle(&song)).unwrap();
            local.refresh_bundle();
            local.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
            local.consume_transport_requests();
            let voice = local.scratch[0].state.active_notes.note_on(7, 3, 60, 0).expect("voice");
            local.scratch[1].state.active_notes.note_on(8, 4, 64, 0).expect("voice");
            // 楽器で鳴っているが、トラックの台帳には無いノート (MIDI FX が出した / note-off がまだ遅れを待っている)。
            heard_by_synth(&mut local).note_on(99, 62, 0, 0.0, 0.0, 1.0);

            // 読み込み中の plugin を持つ行は外れる (同時に止めたなら停止も同じ buffer の頭で消費される)。
            bundle_tx.push(make_bundle_loading(after, false, &[LATENT_DEVICE_ID])).unwrap();
            if with_stop {
                local.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
            }
            local.refresh_bundle();
            local.consume_transport_requests();
            let (first, second) = (row(&local, 1), row(&local, 2));
            assert_eq!(local.cached_schedule.track_programs[first].role, crate::graph::program::TrackRole::Disabled);
            assert_eq!(local.scratch[second].state.active_notes.len(), 1, "外れていない行の台帳は触らない");
            if with_stop {
                local.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
                local.consume_transport_requests();
            }

            // 読み込みが確定して戻る: 外れる前の音の note-off が frame 0 で出る予約のまま。
            bundle_tx.push(make_bundle(after)).unwrap();
            local.refresh_bundle();
            assert_eq!(local.scratch[first].state.pending_offs, vec![(voice, 60)], "停止を挟む: {with_stop}");
            assert!(local.scratch[first].state.active_notes.is_empty());
            let mut left = Vec::new();
            heard_by_synth(&mut local).hear(0, 1.0, |v| left.push(v.note_id));
            assert_eq!(left, vec![99], "楽器が次に受け取る buffer の頭で離す");
        }

        // 外れていたトラックと入れ替わった位置で、鳴っていたトラックが外れる。
        let swapped = |off: u32, tracks: &Arc<Song>| {
            let mut s = (**tracks).clone();
            s.set_tracks_enabled(&[off], false);
            make_bundle(&Arc::new(s))
        };
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        bundle_tx.push(swapped(1, &song)).unwrap();
        local.refresh_bundle();
        let voice = local.scratch[1].state.active_notes.note_on(8, 4, 64, 0).expect("voice");
        bundle_tx.push(swapped(2, &reversed)).unwrap();
        local.refresh_bundle();
        assert_eq!(local.scratch[row(&local, 2)].state.pending_offs, vec![(voice, 64)]);
    }

    /// r.md #157: 再生中のコードの試聴の計画が差し替わったら、前の試聴トラックで鳴っている和音を始末する
    /// (鳴っている状態はトラックの行が持ち、止める口は試聴トラックの行の `emit` と一括消音だけなので、差し替えで
    /// 誰も止めなくなっていた)。
    /// - 試聴トラックを 1 → 2 に替える: トラック 1 の行の次の buffer の頭で Off を出す。
    /// - 前にトラックを挿す: 試聴トラック 1 は行 1 へ移る。鳴っている状態も移り、同じ C を鳴らし直さない。
    /// - 試聴トラックを消す: 状態も捨てる (楽器も一緒に居なくなる)。
    #[test]
    fn 試聴の計画を差し替えると前の試聴トラックの和音を止めるか移った行へ移す() {
        use crate::chord_audition::{ChordAuditionPlan, drain_release, emit};
        use common::model::{Chord, ChordEvent, ChordKind, Voicing};
        let with_chord = |tracks: Vec<Track>| {
            let mut s = Song { tracks, ..Song::default() };
            s.place_chord(ChordEvent::new(0.0, 8.0, Chord::new(0, ChordKind::Major)));
            Arc::new(s)
        };
        let bundle_for = |song: &Arc<Song>, audition: Option<u32>| {
            let mut b = make_bundle(song);
            b.chord_audition = Arc::new(ChordAuditionPlan::build(Some(song), audition, Voicing::Basic));
            b
        };
        // 行 `row` の次の buffer の MIDI: 止める予約の Off (バスの頭) + 試聴の On / Off。(On か, voice id)。
        let next_buffer = |local: &mut ProjectRt, row: usize, beat: f64| {
            let mut out = Vec::with_capacity(common::process_data::MAX_EVENTS);
            let plan = Arc::clone(&local.chord_audition);
            let voices = &mut local.scratch[row].chord_audition;
            drain_release(voices, &mut out);
            if plan.track_id == local.cached_song.as_ref().map(|s| s.tracks[row].id) {
                emit(&plan, voices, beat, 24_000.0, 512, 0, &mut out);
            }
            out.iter()
                .map(|e| match e.event {
                    NoteTransition::On { note_id, .. } => (true, note_id),
                    NoteTransition::Off { note_id, .. } => (false, note_id),
                })
                .collect::<Vec<_>>()
        };
        let song = with_chord(vec![track(1), track(2)]);
        let start = |audition| {
            let (mut local, mut tx, recycle) = harness();
            tx.push(bundle_for(&song, audition)).unwrap();
            local.refresh_bundle();
            let ons = next_buffer(&mut local, 0, 0.0);
            assert!(ons.len() == 4 && ons.iter().all(|e| e.0), "{ons:?}");
            (local, tx, recycle, ons)
        };
        let beat = 512.0 / 24_000.0;

        let (mut local, mut tx, _r, ons) = start(Some(1));
        tx.push(bundle_for(&song, Some(2))).unwrap();
        local.refresh_bundle();
        let offs = next_buffer(&mut local, 0, beat);
        assert_eq!(offs, ons.iter().map(|&(_, id)| (false, id)).collect::<Vec<_>>(), "同じ voice id で止める");
        assert_eq!(next_buffer(&mut local, 1, beat).len(), 4, "新しい試聴トラックで鳴らす");

        let (mut local, mut tx, _r, _) = start(Some(1));
        tx.push(bundle_for(&with_chord(vec![track(3), track(1), track(2)]), Some(1))).unwrap();
        local.refresh_bundle();
        assert!(next_buffer(&mut local, 1, beat).is_empty(), "移った行で鳴り続ける (鳴らし直さない)");
        assert!(next_buffer(&mut local, 0, beat).is_empty(), "前の行 (今は別のトラック) には送らない");

        let (mut local, mut tx, _r, _) = start(Some(1));
        tx.push(bundle_for(&with_chord(vec![track(2)]), Some(1))).unwrap();
        local.refresh_bundle();
        assert!(next_buffer(&mut local, 0, beat).is_empty(), "消えたトラックの和音は楽器ごと居なくなる (残ったトラックには送らない)");
    }

    /// 組み込み Comp / EQ を持つ 2 track + 組み込み Bus Comp / Tone EQ の master。track 1 には追加の Comp も。
    fn native_song(added_comps: u64) -> Arc<Song> {
        use common::model::{Device, NativeDevice, NativeKind};
        let mut s = Song::default();
        let mut t1 = track(1);
        t1.devices = (0..added_comps)
            .map(|k| Device::Native(NativeDevice::new_added(NativeKind::Comp, 1000 + k, 2)))
            .chain([
                Device::Native(NativeDevice::new_builtin(NativeKind::Comp, 11)),
                Device::Native(NativeDevice::new_builtin(NativeKind::Eq, 12)),
            ])
            .collect();
        let mut t2 = track(2);
        t2.devices = vec![Device::Native(NativeDevice::new_builtin(NativeKind::Comp, 21))];
        s.tracks = vec![t1, t2];
        s.master_fx_chain = vec![
            Device::Native(NativeDevice::new_builtin(NativeKind::BusComp, 31)),
            Device::Native(NativeDevice::new_builtin(NativeKind::ToneEq, 32)),
        ];
        Arc::new(s)
    }

    /// telemetry の固定面と、`song` の GR を持つ内蔵 device を全部載せられる伸びる面 (本番の publish と同じ容量の決め方)。
    fn telemetry(tag: &str, song: &Song, sched: &Schedule) -> (AudioBridgeHandle, usize, Arc<TelemetryPlane>) {
        let bridge = AudioBridgeHandle::create(&format!("daw01_test_native_gr_{tag}_{}", std::process::id())).unwrap();
        let slot = bridge.claim_project_slot(ProjectKey(1)).unwrap();
        let need = common::audio_bridge::PlaneCapacity {
            tracks: song.tracks.len() as u32,
            native_meters: sched.native_meter_count() as u32,
            mod_sources: 0,
            launcher_rows: 0,
        };
        let plane = TelemetryPlane::create(
            bridge.os_id(),
            common::audio_bridge::plane_id(std::process::id(), 1),
            common::audio_bridge::PlaneCapacity::default().grown_for(&need),
        )
        .unwrap();
        (bridge, slot, Arc::new(plane))
    }

    /// r.md #129 §11.1: GR 面は `meter` 付き device だけから出る (EQ 系は出ない)。**数に枠は無い** — 追加の Comp が
    /// 何百あっても全部 id 付きで届く (`docs/plan_unbounded_tracks.md` §2.6)。
    #[test]
    fn native_gr_is_published_by_id_from_processed_programs_only() {
        for (added, tag) in [(1, "one"), (300, "many")] {
            let (mut local, mut bundle_tx, _recycle_rx) = harness();
            let song = native_song(added);
            bundle_tx.push(make_bundle(&song)).unwrap();
            local.refresh_bundle();
            let (bridge, slot, plane) = telemetry(tag, &song, &local.cached_schedule);
            local.plane = Some(Arc::clone(&plane));
            local.stage_native_gr(|id| -(id as f32));
            local.publish_meters(bridge.project(slot), 0);
            let mut out = Vec::new();
            assert!(plane.read_native_meters(&mut out));
            assert_eq!(out.len() as u64, added + 3, "追加 + 組み込み (11 / 21 / 31)");
            assert!(out.iter().all(|&(id, gr)| gr.gr_db() == -(id as f32)));
            assert!([11, 21, 31, 1000].iter().all(|want| out.iter().any(|(id, _)| id == want)), "{out:?}");
        }
    }
}

/// `docs/plan_project_tabs.md` §3.5: 複数 project の transport 独立性とミックス、
/// slot の生成 / 撤去。
#[cfg(test)]
mod multi_project_tests {
    use super::*;
    use common::model::{Song, Track};

    #[allow(clippy::field_reassign_with_default)]
    fn track(id: u32) -> Track {
        let mut t = Track::default();
        t.id = id;
        t
    }

    struct Rig {
        dev: DeviceRt,
        cmd_tx: EngineCommandSender,
        project_tx: rtrb::Producer<ProjectDelivery>,
        project_recycle_rx: rtrb::Consumer<Box<ProjectRt>>,
        _device_tx: rtrb::Producer<DeviceBundle>,
        _device_recycle_rx: rtrb::Consumer<DeviceBundle>,
        bridge: AudioBridgeHandle,
        scope: common::scope_bridge::ScopeBridgeHandle,
        device_scope: DeviceScopeBridgeHandle,
        engine: Arc<EngineShared>,
    }

    fn rig(tag: &str) -> Rig {
        let engine = Arc::new(EngineShared::new());
        let (cmd_tx, cmd_rx) = EngineCommandSender::channel();
        let (project_tx, project_rx) = rtrb::RingBuffer::new(8);
        let (project_recycle_tx, project_recycle_rx) = rtrb::RingBuffer::new(8);
        let (device_tx, device_rx) = rtrb::RingBuffer::new(4);
        let (device_recycle_tx, device_recycle_rx) = rtrb::RingBuffer::new(4);
        let dev = DeviceRt::new(
            common::process_data::MAX_FRAMES,
            cmd_rx,
            Arc::clone(&engine),
            project_rx,
            project_recycle_tx,
            device_rx,
            device_recycle_tx,
        );
        let pid = std::process::id();
        let bridge = AudioBridgeHandle::create(&format!("daw01_test_mp_{tag}_{pid}")).unwrap();
        let scope = common::scope_bridge::ScopeBridgeHandle::create(&format!(
            "daw01_test_mp_scope_{tag}_{pid}"
        ))
        .unwrap();
        let device_scope = DeviceScopeBridgeHandle::create(&format!("daw01_test_mp_dscope_{tag}_{pid}")).unwrap();
        Rig {
            dev,
            cmd_tx,
            project_tx,
            project_recycle_rx,
            _device_tx: device_tx,
            _device_recycle_rx: device_recycle_rx,
            bridge,
            scope,
            device_scope,
            engine,
        }
    }

    /// off-thread 側と同じ手順で project slot を開く (recv loop の `OpenProject`)。
    fn open(r: &mut Rig, key: ProjectKey) -> (Arc<ProjectShared>, rtrb::Producer<RtBundle>) {
        let slot = r.bridge.claim_project_slot(key).unwrap();
        let (shared, pool_rx, pool_recycle_tx) = ProjectShared::new_with_stretch_rings(key, slot);
        let shared = Arc::new(shared);
        let (bundle_tx, bundle_rx) = rtrb::RingBuffer::new(8);
        let (recycle_tx, _recycle_rx) = rtrb::RingBuffer::new(8);
        std::mem::forget(_recycle_rx);
        let rt = ProjectRt::new(
            common::process_data::MAX_FRAMES,
            Arc::clone(&shared),
            bundle_rx,
            recycle_tx,
            pool_rx,
            pool_recycle_tx,
        );
        r.project_tx.push(ProjectDelivery::Open(Box::new(rt))).ok().unwrap();
        let mut map = (**r.engine.projects.load()).clone(); // arch-lint: allow-arcswap-load (test)
        map.insert(key, Arc::clone(&shared));
        r.engine.projects.store(Arc::new(map));
        (shared, bundle_tx)
    }

    fn song_with_tracks(n: u32) -> Arc<Song> {
        let mut s = Song::default();
        for i in 1..=n {
            s.tracks.push(track(i));
        }
        Arc::new(s)
    }

    fn bundle(song: &Arc<Song>) -> RtBundle {
        RtBundle {
            song: Some(Arc::clone(song)),
            song_index: Arc::new(SongIndex::build(song)),
            song_bounds: SongBounds::of(Some(song), 48_000, &common::tempo_map::TempoMap::from_song(song)),
            tempo_map: Arc::new(common::tempo_map::TempoMap::from_song(song)),
            schedule: Some(
                crate::graph::compile_schedule(
                    song,
                    &crate::graph::DeviceLatencies::new(),
                    &crate::graph::LoadingDevices::new(),
                    48_000,
                    common::protocol::RenderScope::Mix,
                )
                .unwrap(),
            ),
            reset_song_scoped_state: false,
            // 本番 (`project_ctl::publish_bundle`) と同じく song と同じ便で運ぶ。
            scratch_growth: Some(crate::mixer::ScratchGrowth::new(0, song.tracks.len())),
            launcher_growth: Some(crate::launcher::LauncherGrowth::for_song(song)),
            plane: None,
            follower_maps: None,
            plugin_refs: Arc::new(HashMap::new()),
            preview_sequence: None,
            loop_region: common::model::LoopRegion::default(),
            recording_lanes: Arc::new(RecordingLanes::new()),
            chord_audition: Arc::default(),
            audio_clip_renderer: Arc::new(AudioClipRenderer::empty()),
            device_scope_watch: [0; MAX_DEVICE_SCOPES],
            mod_plan: None,
            mod_phase_table: None,
            input_stage: None,
            audio_take: None,
        }
    }

    fn run(r: &mut Rig, buffers: usize) {
        for _ in 0..buffers {
            r.dev.process_buffer(
                &r.bridge,
                &r.scope,
                &r.device_scope,
                48_000,
                256,
                crate::device::input::DeviceIo::NONE,
            );
        }
    }

    /// r.md #156: デバイスの入力は、モニターが効いているトラック (オン、または自動で録音待機中) のチェーンを通って
    /// マスターへ出る (止まっていても)。オフ・自動で待機していない・背景のタブでは出ない。
    /// r.md #158: 音声を録れないトラック (画像を置いた) では、音声入力を保存したままでも出ない (入力メーターも)。
    #[test]
    fn モニターが効いているトラックだけ入力がマスターへ出る() {
        use crate::device::input::{DeviceIo, InputBlock};
        use common::audio_device::ChannelRange;
        use common::model::{Clip, ClipContent, ImageContent, MonitorMode, TrackInput};
        const N: usize = 256;
        let key = ProjectKey(1);
        // デバイスの入力 ch 2 だけに音がある (ch 番号で引けていること)。
        let mut data = vec![0.0_f32; N * 3];
        for (i, s) in data[2 * N..].iter_mut().enumerate() {
            *s = 0.25 + i as f32 / 1024.0;
        }
        // (モニター, 録音待機, アクティブなタブか, 画像を置いたトラックか, 聞こえるか)
        let cases = [
            (MonitorMode::Off, true, true, false, false),
            (MonitorMode::Auto, false, true, false, false),
            (MonitorMode::Auto, true, true, false, true),
            (MonitorMode::On, false, true, false, true),
            (MonitorMode::On, true, false, false, false),
            (MonitorMode::On, true, true, true, false),
        ];
        for (i, (monitor, armed, active, image, heard)) in cases.into_iter().enumerate() {
            let mut r = rig(&format!("monitor{i}"));
            let (_shared, mut bundle_tx) = open(&mut r, key);
            r.engine.scope_project.store(if active { key.0 } else { 99 }, Ordering::Release);
            let mut t = track(1);
            t.input = TrackInput::AudioMono { channel: 2 };
            t.monitor = monitor;
            t.armed = armed;
            let mut song = Song::default();
            if image {
                let content_id = song.alloc_content(ClipContent::Image(ImageContent::default()), String::new());
                t.clips = vec![Clip { id: 1, start_beat: 64.0, length_beats: 4.0, content_id, ..Clip::default() }];
            }
            song.tracks = vec![t];
            let song = Arc::new(song);
            let mut b = bundle(&song);
            b.input_stage = Some(crate::graph::input_stage::InputStage::new(
                &crate::graph::input_stage::input_plan(&song),
                common::process_data::MAX_FRAMES,
            ));
            bundle_tx.push(b).ok().unwrap();
            for k in 0..4 {
                let io = DeviceIo {
                    input: InputBlock::new(&data, N, N, ChannelRange { first: 0, count: 3 }, k * N as u64),
                    out_frame: k * N as u64,
                    input_latency_frames: 0,
                    output_latency_frames: 0,
                    ..DeviceIo::NONE
                };
                r.dev.process_buffer(&r.bridge, &r.scope, &r.device_scope, 48_000, N, io);
            }
            let case = format!("{monitor:?} armed={armed} active={active} image={image}");
            if heard {
                // フェーダー 1.0・pan 中央なので、モノの入力がそのまま L / R に出る。
                for ch in [&r.dev.master_l, &r.dev.master_r] {
                    for (o, s) in ch[..N].iter().zip(&data[2 * N..]) {
                        assert!((o - s).abs() < 1e-6, "{case}: {o} != {s}");
                    }
                }
            } else {
                assert!(r.dev.master_l[..N].iter().chain(&r.dev.master_r[..N]).all(|&v| v == 0.0), "{case}");
            }
            // 録音待機でモニターしていなければ、入力メーターのために入力を読み続ける (アクティブなタブだけ)。
            assert_eq!(r.dev.any_input_live(), heard || (armed && active && !image), "{case}");
        }
    }

    /// **1 件のまとまりに載った transport 要求とランチャー操作は、同じ buffer で効く。** 以前は受信スレッドが
    /// transport を共有面の atomic へ、ランチャーの操作を ring へ別々に書いていて、間に buffer が挟まると
    /// 「seek + 再生開始」だけが先に消費され、セルの頭出しが 1 buffer 遅れた (位相がアレンジとずれたまま回る)。
    #[test]
    fn まとまりの_transport_とランチャー操作は同じ_buffer_で効く() {
        use crate::launcher::{LaunchRequest, RowKey, RowPhase};
        use common::model::{Clip, LaunchSettings, Scene, SessionClip};
        let mut song = Song { bpm: 120.0, ..Song::default() };
        song.scenes = vec![Scene::new(1)];
        let mut t = track(1);
        t.session_clips.push(SessionClip {
            scene_id: 1,
            clip: Clip { id: 10, start_beat: 0.0, length_beats: 4.0, ..Clip::default() },
            launch: LaunchSettings::default(),
        });
        song.tracks.push(t);
        let song = Arc::new(song);
        let key = ProjectKey(1);
        // 6.5 拍 (120 BPM / 48 kHz = 24,000 samples / 拍)。
        let seek = 156_000_u64;
        let launch_beat = |r: &Rig| match r.dev.projects[0].launcher.rows().track_row(0).tail {
            RowPhase::Cell { launch_beat, .. } => Some(launch_beat),
            _ => None,
        };

        let mut r = rig("atomic");
        let (a, mut a_tx) = open(&mut r, key);
        a_tx.push(bundle(&song)).ok().unwrap();
        run(&mut r, 1);

        // ピアノロールの `f` が送る中身: seek + 再生開始 + セルをその拍から + 他行の揃え。
        let mut batch = AtomicBatch::default();
        for item in [
            BatchItem::Seek(seek),
            BatchItem::Playback(PlaybackCommand::Play),
            BatchItem::Launch(LaunchRequest::CellFrom { key: RowKey::track(1), clip_id: 10, phase_beats: 2.5 }),
            BatchItem::Launch(LaunchRequest::RephaseRunning { phase_beats: 2.5 }),
        ] {
            batch.push(item).unwrap();
        }
        r.cmd_tx.send(EngineCommand::Atomic { project: key, batch });
        run(&mut r, 1);
        assert!(r.dev.projects[0].playing);
        assert_eq!(a.playhead.load(Ordering::Acquire), seek + 256);
        let got = launch_beat(&r).expect("セルが鳴っている");
        assert!((got - 4.0).abs() < 1e-9, "セルの 2.5 拍目が song の 6.5 拍に乗っていない: {got}");

        // transport 要求だけのまとまり (ふつうの Stop) も同じ口で届く。
        r.cmd_tx.send(EngineCommand::Atomic { project: key, batch: AtomicBatch::of(BatchItem::Playback(PlaybackCommand::Stop)) });
        run(&mut r, 1);
        assert!(!r.dev.projects[0].playing);
    }

    #[test]
    fn 片方だけ_play_するともう片方の_playhead_は動かない() {
        let mut r = rig("transport");
        let (a, mut a_tx) = open(&mut r, ProjectKey(1));
        let (b, mut b_tx) = open(&mut r, ProjectKey(2));
        a_tx.push(bundle(&song_with_tracks(1))).ok().unwrap();
        b_tx.push(bundle(&song_with_tracks(1))).ok().unwrap();
        run(&mut r, 1);
        assert_eq!(r.dev.projects.len(), 2, "2 slot とも RT に届く");

        a.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        run(&mut r, 4);
        assert_eq!(a.playhead.load(Ordering::Acquire), 256 * 4, "A は進む");
        assert_eq!(b.playhead.load(Ordering::Acquire), 0, "B は止まったまま");
        assert!(r.bridge.find_project(ProjectKey(1)).unwrap().playing());
        assert!(!r.bridge.find_project(ProjectKey(2)).unwrap().playing());
        assert!(r.dev.any_playing());

        // B も再生 → 両方独立に進む。A を止めても B は続く。
        b.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        run(&mut r, 2);
        a.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
        run(&mut r, 3);
        assert_eq!(a.playhead.load(Ordering::Acquire), 256 * 6);
        assert_eq!(b.playhead.load(Ordering::Acquire), 256 * 5);
        assert!(r.dev.any_playing());
    }

    /// 基準の BPM が 120 で、`points` = `(拍, BPM)` のテンポカーブ (値を保持する階段) を引いた曲。
    /// `clip_end` は最後のクリップの終端。
    fn song_with_tempo(points: &[(f64, f64)], clip_end: f64) -> Arc<Song> {
        use common::model::{
            AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget,
            Clip, ClipContent,
        };
        let mut s = Song { bpm: 120.0, ..Song::default() };
        let mut t = track(1);
        t.clips.push(Clip { id: 1, length_beats: clip_end, ..Clip::default() });
        s.tracks.push(t);
        let cid = s.alloc_content_id();
        let points = points
            .iter()
            .map(|&(time_beat, value)| AutomationPoint { id: 0, time_beat, value, curve: AutomationCurve::Hold })
            .collect();
        s.clip_contents.insert(cid, ClipContent::Automation(AutomationContent { next_point_id: 0, points }));
        s.song_lanes.push(AutomationLane {
            id: 1,
            clips: vec![AutomationClip {
                id: 1,
                name: "t".into(),
                start_beat: 0.0,
                length_beats: 200.0,
                content_id: cid,
                content_offset_beats: 0.0,
                color: None,
            }],
            ..AutomationLane::new(AutomationTarget::SongTempo, 60.0)
        });
        Arc::new(s)
    }

    /// テンポカーブのある曲のループは、基準の BPM ではなく指定した拍で折り返す。
    #[test]
    fn テンポカーブの曲のループは指定した拍で折り返す() {
        let mut r = rig("tempo_loop");
        let (a, mut a_tx) = open(&mut r, ProjectKey(1));
        let mut b = bundle(&song_with_tempo(&[(0.0, 60.0)], 100.0));
        b.loop_region = common::model::LoopRegion { enabled: true, start_beat: 1.0, end_beat: 2.0 };
        a_tx.push(b).ok().unwrap();
        run(&mut r, 1);
        a.playback.store(PlaybackCommand::Play as u8, Ordering::Release);

        // 基準の 120 BPM で換算すると拍 2 = 48,000 サンプルで折り返してしまう。
        run(&mut r, 200);
        assert_eq!(a.playhead.load(Ordering::Acquire), 51_200, "拍 2 (96,000) の手前では折り返さない");
        run(&mut r, 174);
        assert_eq!(a.playhead.load(Ordering::Acquire), 95_744, "折り返す直前");
        run(&mut r, 1);
        assert_eq!(a.playhead.load(Ordering::Acquire), 48_000, "拍 2 で拍 1 (48,000) へ戻る");
    }

    /// テンポカーブのある曲の自動停止は、基準の BPM ではなく最後のクリップの終端で起きる。
    #[test]
    fn テンポカーブの曲は最後のクリップの終端で止まる() {
        let mut r = rig("tempo_end");
        let (a, mut a_tx) = open(&mut r, ProjectKey(1));
        a_tx.push(bundle(&song_with_tempo(&[(0.0, 60.0)], 2.0))).ok().unwrap();
        run(&mut r, 1);
        a.playback.store(PlaybackCommand::Play as u8, Ordering::Release);

        // 基準の 120 BPM で換算すると拍 2 = 48,000 サンプルで止まってしまう。
        run(&mut r, 200);
        assert!(r.bridge.find_project(ProjectKey(1)).unwrap().playing(), "拍 2 (96,000) の手前では止まらない");
        run(&mut r, 176);
        assert!(!r.bridge.find_project(ProjectKey(1)).unwrap().playing(), "拍 2 で止まる");
        assert_eq!(a.playhead.load(Ordering::Acquire), 96_000, "止まった位置は拍 2");
    }

    /// テンポは刻みごとに変わるので、鳴っている拍はテンポ表とわずかにずれる。
    /// 折り返しは表ではなく鳴っている拍で判定するので、端で巻き戻り、同じ buffer の残りは始まりから続く。
    #[test]
    fn 段差テンポの曲のループは鳴っている拍で折り返す() {
        let mut r = rig("tempo_step");
        let (a, mut a_tx) = open(&mut r, ProjectKey(1));
        let mut b = bundle(&song_with_tempo(&[(0.0, 120.0), (8.3333, 60.0)], 100.0));
        b.loop_region = common::model::LoopRegion { enabled: true, start_beat: 8.0, end_beat: 9.0 };
        a_tx.push(b).ok().unwrap();
        run(&mut r, 1);
        a.playback.store(PlaybackCommand::Play as u8, Ordering::Release);

        let mut last = 0.0;
        for _ in 0..2_000 {
            run(&mut r, 1);
            let now = r.dev.projects[0].playhead_beats;
            if now < last {
                assert!(last < 9.0, "ひとつ前の buffer で端を越えていた: {last}");
                assert!(now > 8.0 - 1e-3 && now < 8.02, "拍 8 へ戻って続く: {now}");
                return;
            }
            last = now;
        }
        panic!("折り返さなかった (最後の拍 {last})");
    }

    /// 計画書 §3.5: **出力はミックス**。1 デバイスの master は開いている全 project の
    /// 和で、タブを増やしても片方が置き換わったり消えたりしない。
    ///
    /// 音源にはメトロノーム (曲が空でも必ず鳴る monitoring の音) を使い、同じ曲・同じ
    /// 位置で鳴らした 1 project の出力と比べる。
    #[test]
    fn 開いている全_project_の音がデバイスの_master_で合算される() {
        // 参照: 1 project だけの rig。
        let mut solo = rig("mix_solo");
        let (c, mut c_tx) = open(&mut solo, ProjectKey(1));
        c_tx.push(bundle(&song_with_tracks(1))).ok().unwrap();
        run(&mut solo, 1);
        c.metronome_enabled.store(true, Ordering::Release);
        c.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        run(&mut solo, 1);
        let one: Vec<f32> = solo.dev.master_l[..256].to_vec();
        assert!(one.iter().any(|v| v.abs() > 0.0), "1 project でも master に音が出る");

        // 同じ曲・同じ位置を 2 project で鳴らす。
        let mut r = rig("mix_two");
        let (a, mut a_tx) = open(&mut r, ProjectKey(1));
        let (b, mut b_tx) = open(&mut r, ProjectKey(2));
        a_tx.push(bundle(&song_with_tracks(1))).ok().unwrap();
        b_tx.push(bundle(&song_with_tracks(1))).ok().unwrap();
        run(&mut r, 1);
        for p in [&a, &b] {
            p.metronome_enabled.store(true, Ordering::Release);
            p.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        }
        run(&mut r, 1);
        for (i, (&two, &one)) in r.dev.master_l[..256].iter().zip(one.iter()).enumerate() {
            assert!((two - one * 2.0).abs() < 1e-6, "frame {i}: {two} != {one} * 2");
        }
    }

    #[test]
    fn close_した_project_は_rt_から外れて_off_thread_へ戻る() {
        let mut r = rig("close");
        let (_a, _a_tx) = open(&mut r, ProjectKey(1));
        let (_b, _b_tx) = open(&mut r, ProjectKey(2));
        run(&mut r, 1);
        assert_eq!(r.dev.projects.len(), 2);
        r.project_tx.push(ProjectDelivery::Close(ProjectKey(1))).ok().unwrap();
        run(&mut r, 1);
        assert_eq!(r.dev.projects.len(), 1);
        assert_eq!(r.dev.projects[0].key, ProjectKey(2));
        let recycled = r.project_recycle_rx.pop().expect("撤去した ProjectRt が戻る");
        assert_eq!(recycled.key, ProjectKey(1));
        // 未知の key への Close は無視される。
        r.project_tx.push(ProjectDelivery::Close(ProjectKey(9))).ok().unwrap();
        run(&mut r, 1);
        assert_eq!(r.dev.projects.len(), 1);
    }

    /// 録音の途中で閉じた project の録音は、閉じた所で終わる (入力が届き続けても、録り続けない)。
    #[test]
    fn 録音中に_close_した_project_の録音は終わる() {
        use common::audio_take::{AudioTakeRequest, AudioTakeSpec};
        use common::protocol::AudioEvent;
        let key = ProjectKey(1);
        let mut r = rig("close_recording");
        let (_a, _a_tx) = open(&mut r, key);
        run(&mut r, 1);
        let wav = crate::audio_rec::tests::TempWav::new("close");
        let (mut hub, mut tap) = crate::audio_rec::channel();
        let (out_tx, mut done) = tokio::sync::mpsc::unbounded_channel();
        let input = common::model::TrackInput::AudioMono { channel: 0 };
        let takes = vec![AudioTakeSpec { track_id: 1, input, path: wav.0.clone() }];
        let ctl = hub.start(key, AudioTakeRequest { take_id: 1, takes }, 48_000, out_tx);
        let take = &mut r.dev.projects[0].take;
        take.install(Some(Arc::clone(&ctl)));
        let block =
            TakeBlock { live: true, playhead: 0, beat: 0.0, out_frame: 0, frames: 256, latency: 0, pdc: 0 };
        take.observe(block);

        r.project_tx.push(ProjectDelivery::Close(key)).ok().unwrap();
        ctl.request_stop();
        run(&mut r, 1);

        let input = [0.5_f32; 256];
        let frames = (0..300_u64).find_map(|k| {
            tap.capture_block(k * 256, 256, |_| Some(&input));
            std::thread::sleep(std::time::Duration::from_millis(10));
            std::iter::from_fn(|| done.try_recv().ok()).find_map(|e| match e {
                AudioEvent::AudioTakesFinished { result, .. } => Some(result.takes[0].frames),
                _ => None,
            })
        });
        assert_eq!(frames, Some(256), "閉じた後も録り続けている");
    }

    #[test]
    fn 書き出し中は全_project_の_playhead_が止まり_解除で続く() {
        let mut r = rig("export");
        let (a, mut a_tx) = open(&mut r, ProjectKey(1));
        a_tx.push(bundle(&song_with_tracks(1))).ok().unwrap();
        run(&mut r, 1);
        a.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        run(&mut r, 2);
        assert_eq!(a.playhead.load(Ordering::Acquire), 512);
        r.engine.export_running.store(true, Ordering::Release);
        run(&mut r, 3);
        assert_eq!(a.playhead.load(Ordering::Acquire), 512, "書き出し中は進まない");
        assert!(
            !r.engine.live_rendering.load(Ordering::SeqCst),
            "無音で抜けた buffer も印を下ろす (でないと書き出しが live の終わりを待ち続ける)"
        );
        r.engine.export_running.store(false, Ordering::Release);
        run(&mut r, 2);
        assert_eq!(a.playhead.load(Ordering::Acquire), 1024, "続きから進む");
    }
}
