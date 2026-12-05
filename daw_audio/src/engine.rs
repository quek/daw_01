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
//!   駆動し、project ごとに live/export 共通の [`crate::graph::render_master_buffer`]
//!   で bus を描いて**加算**する。
//!
//! plugin dispatch は **有界** (`DISPATCH_TIMEOUT_MS`)。timeout した device は
//! [`PluginEntry::quarantined`]、pair は [`SyncSlot::poisoned`] で隔離され
//! (poisoning contract は `common::plugin_ref` module doc)、通知は notify
//! thread (`main.rs`) がフラグを poll して `AudioEvent` を送る。

#![allow(dead_code)]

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
use crate::graph::{DelayLine, DeviceScopeTap, NativeIo, Schedule, render_master_buffer};
use crate::launcher::LauncherGrowth;
use crate::metronome::{ClickVoice, render_metronome};
use crate::mixer::TrackScratch;
use crate::mod_plan_publish::ModPlanDelivery;
use crate::mod_tick::FollowerMaps;
use crate::native_dsp::MasterLimiterState;
use crate::sampler::{SamplerRig, SamplerRt};
use crate::sequencer::NoteTransition;

pub use crate::engine_shared::*;

/// Debug-only の heartbeat ログに載せる track / device の数 (診断用。容量内でだけ積み、RT で伸ばさない)。
#[cfg(debug_assertions)]
const HEARTBEAT_LOG_ITEMS: usize = 32;

/// 同時に開けるプロジェクト数 (`audio_bridge::MAX_PROJECTS` と同じ SSoT)。
/// [`DeviceRt::projects`] はこの容量で事前確保し、RT で伸びない。
pub const MAX_PROJECTS: usize = common::audio_bridge::MAX_PROJECTS;

/// 鍵盤プレビュー note の `note_id`。 sequencer が振る `sing_note_id` /
/// `talk_event_id` (= `[0, 1 << 28)` ∪ high band) のどちらとも衝突しない sentinel。
/// CLAP/VST3 は `note_id` を無視し、 builtin は key 一致で発音/停止するので、
/// on/off で同値であれば voice 対応が取れる。
pub(crate) const PREVIEW_NOTE_ID: u32 = common::process_data::NOTE_ID_NONE;

/// IPC 受信ループから audio thread へ渡す軽量コマンド。毎 buffer 頭の
/// `pump_commands` で drain される。project 宛のものは `project` で
/// [`DeviceRt::projects`] を線形走査 (≤ `MAX_PROJECTS`) して配る。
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
    /// 鍵盤レーン click のプレビュー note-on (gui_01 #055)。 `track` は
    /// song.tracks の Vec index (= main.rs が `track_id` から現 song snapshot
    /// で解決済)、 `velocity` は normalized 0..=1。 `pump_commands` が該当
    /// track の `pending_preview` に積み、 `process_track_owned` が次の
    /// dispatch で frame 0 に注入する。
    PreviewNoteOn {
        project: ProjectKey,
        track: usize,
        pitch: u8,
        velocity: f64,
    },
    /// 鍵盤プレビューの note-off (gui_01 #055)。 `track` は note-on と同じ
    /// Vec index。
    PreviewNoteOff {
        project: ProjectKey,
        track: usize,
        pitch: u8,
    },
    /// Global Sampler の試聴 (`docs/plan_global_sampler.md` §3.2)。リングの
    /// `[start, end)` を master へ加算する。デバイス全体。
    SamplerPreview { start: u64, end: u64 },
    SamplerPreviewStop,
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
/// - **delta** field (`schedule` と、それと対の `input_delay_replacements` / `follower_maps`、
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
    /// `ModSource::id`) も `TrackScratch` の index も Song スコープの名前なので、
    /// project を跨ぐと別物同士が一致してしまう。引き継ぐと前 project の PDC
    /// リングに残った音声や follower の envelope が新 project の頭に混ざる。
    pub reset_song_scoped_state: bool,
    /// schedule が要求する **track ごとの入力遅延線** (index = track index、遅延 0 の track は `None`)。
    /// `TrackScratch` は遅延線を先に確保しない (`docs/plan_unbounded_tracks.md` §2.2) ので、schedule を
    /// 載せる便は自分が要る遅延線を必ず全部持つ。install 時に容量が足りない行だけ swap し、旧 line は
    /// この Vec に残って recycle で off-thread drop される (schedule が `None` のときは常に空)。
    pub input_delay_replacements: Vec<Option<DelayLine>>,
    /// **成長便**: この project の per-track scratch の **追加分の行だけ** (`None` = 据え置き、
    /// [`crate::mixer::ScratchGrowth`])。既存の行の走行状態 (入力遅延リング / stretch engine / 鳴っている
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
    /// 走行状態 (位相) は install で捨たれるが、次の buffer で `locate` が
    /// 位相表から張り直すので聴感上の段差にはならない。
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
    /// 持っていなければ `older` のものを引き継ぐ。`input_delay_replacements`
    /// は採用した schedule 用に off-thread で確保された line なので、必ず
    /// schedule と同じ bundle 由来のものを連れて行く。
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
            // self 側 (値のみ更新) は常に空 Vec だが、drop を RT で走らせない
            // ため代入ではなく swap で older に載せて返す。
            std::mem::swap(
                &mut self.input_delay_replacements,
                &mut older.input_delay_replacements,
            );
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
    /// この project の共有面 (transport / preroll / master_gain / renderer)。
    pub shared: Arc<ProjectShared>,
    /// `AudioBridge` の slot index (claim 時に確定)。
    pub telemetry_slot: usize,
    /// 今書いている伸びる telemetry 面 (bundle 由来。まだ届いていなければ `None` = publish しない)。
    pub plane: Option<Arc<TelemetryPlane>>,
    /// per-track scratch (曲の本数ぶん、`RtBundle::scratch_growth` で伸びる)。The audio
    /// loop indexes into this with the current Song's track index — no
    /// resize, no allocation in the RT path.
    pub scratch: Vec<TrackScratch>,
    /// この project の master 出力 (= `render_master_buffer` の出力 + metronome)。
    /// デバイス最終ミックスへは [`DeviceRt::process_buffer`] が**加算**する。
    pub bus_l: Vec<f32>,
    pub bus_r: Vec<f32>,
    /// Whether the transport was rolling on the previous buffer. Used to
    /// detect Play/Stop transitions and reset the playhead / queue
    /// note-offs cleanly.
    pub playing: bool,
    /// [`Self::begin_buffer`] が transport 要求を消費する**前**の `playing`
    /// (r.md #87: 「停止中に撃ったか」の判定に要る)。
    was_playing: bool,
    /// Phase 5 Step 5.2 (`docs/plan_automation.md` §10): accumulated
    /// beat-domain playhead。 buffer 頭の拍とテンポは変調の刻み (`ModTickRunner::run_buffer` →
    /// `common::mod_graph::next_mark`、テンポカーブ + テンポの変調) が解く。 Play edge / SeekTo IPC では
    /// tempo map で逆算する。
    pub playhead_beats: f64,
    /// Phase 5 Step 5.2: 前 buffer 末の sample-domain playhead。 次 buffer 頭
    /// で `shared.playhead != last_known_playhead` のとき seek が発生したと
    /// 判定し、 `playhead_beats` を再初期化する。 初期値 `u64::MAX` は
    /// 「未確定」 (= 最初の buffer は必ず seek 扱いで初期化される)。
    pub last_known_playhead: u64,
    /// 直近の buffer の sample rate (`0` = まだ描いていない)。bundle の差し替え ([`Self::refresh_bundle`]) で
    /// テンポの写像が替わったとき、再生位置を引き直すのに使う (r.md #147)。
    last_sample_rate: u32,
    /// metronome click voice 状態 (mono single-voice)。 `Some` なら active
    /// (= まだ decay 中)。 詳細は `crate::metronome`。
    pub metronome_voice: Option<ClickVoice>,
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
    /// [`crate::mod_tick::eval_plane`] で満たし (= follower は前 buffer の
    /// envelope、generator はこの刻みの song 位置から算出)、audio worker へ
    /// 渡して volume / pan / plugin param の `mod_routings` を変調する。
    /// buffer をまたいで再利用する (warm 後は確保が起きない)。
    pub mod_tick: crate::mod_tick::ModTickRunner,
    /// r.md #89: `Schedule` と plan の対応表 (bundle 由来、`FollowerMaps`)。plan / schedule の
    /// どちらかが変わった便に同梱されて届く (刻みごとの線形探索を避けるための表)。
    pub follower_maps: FollowerMaps,
    /// r.md #129: master のフェーダー後 Limiter の状態 (先読みリングは `new` で 1 回だけ確保)。
    /// live 用の 1 個 — 書き出しは `export` が毎回新品を作る。同じタブで別ファイルを開いたら
    /// `refresh_bundle` が reset する (§18-M)。
    pub master_limiter: MasterLimiterState,
    /// stall の窓 (`crate::audio_worker` の module doc): この project の描画が `PoolRun::InFlight` で戻ってから、
    /// 文脈を持ったまま走る runner (生き残り) がそれを手放すまでの間、生き残りが借りている rig を持つ (`Some` の
    /// 間、RT はこの project に触らない — `DeviceRt` の module doc)。窓が閉じたら `DeviceRt` が off-thread へ返す。
    pub window: Option<Arc<WorkerRig>>,
    /// GUI へ出す transport の観測値 (先読みのときは聞こえている回まで遅らせる — [`TransportOut`])。
    pub transport_out: TransportOut,
    /// r.md #156: デバイス入力の受け皿 (bundle 由来)。毎 buffer、描画の前に写す。
    pub input_stage: InputStage,
    /// r.md #156: オーディオ入力の録音の、描画側の状態 (どの block から / まで取り込むか)。
    pub take: TakeDrive,
    /// Debug-only: playhead at the last heartbeat log. Throttles
    /// `engine heartbeat` to once per second of audio time.
    #[cfg(debug_assertions)]
    pub last_heartbeat_playhead: u64,
    /// Debug-only: pre-allocated scratch for the heartbeat log so the RT
    /// path doesn't allocate when the throttle window opens. Cleared and
    /// re-extended on each emit **within its fixed capacity** (診断ログなので先頭の数本だけ出す)。
    #[cfg(debug_assertions)]
    pub heartbeat_track_peaks: Vec<(f32, f32, bool)>,
    #[cfg(debug_assertions)]
    pub heartbeat_device_ids: Vec<u64>,
}

/// [`ProjectRt::render_buffer`] に渡す、デバイス側が所有する資源。
pub struct DeviceCtx<'a> {
    /// `Arc` で渡すのは、描画が stall の窓を開けたら project がその rig を持ち続けるため (`ProjectRt::window`)。
    pub worker: Option<&'a Arc<WorkerRig>>,
    /// この project が Global Sampler の録音源に縛られているときだけ `Some`。
    pub sampler: Option<&'a SamplerRig>,
    pub sampler_rt: &'a mut SamplerRt,
    /// この project が scope (マスターメーター) の対象のときだけ `Some`。
    pub scope: Option<&'a common::scope_bridge::ScopeBridgeHandle>,
    /// r.md #129: device scope (EQ Par のスペクトラム) の書き先。scope の対象の project だけ `Some`。
    pub device_scope: Option<DeviceScopeCtx<'a>>,
    /// stream 開始からの累積 render フレーム数 (MIDI 試聴シーケンスの時計)。
    pub frames_rendered: u64,
    /// r.md #156: この描画ブロックのデバイスの入出力 (入力 ch の音・出ていく時点・レイテンシ、
    /// `crate::device::input`)。入力をトラックへ流すのは「聴き方」の側 — 書き出しには渡らない。
    pub io: crate::device::input::DeviceIo<'a>,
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
            bus_l: vec![0.0; max_frames],
            bus_r: vec![0.0; max_frames],
            playing: false,
            was_playing: false,
            playhead_beats: 0.0,
            last_known_playhead: u64::MAX,
            last_sample_rate: 0,
            metronome_voice: None,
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
            window: None,
            transport_out: TransportOut::default(),
            input_stage: InputStage::default(),
            take: TakeDrive::default(),
            #[cfg(debug_assertions)]
            last_heartbeat_playhead: 0,
            #[cfg(debug_assertions)]
            heartbeat_track_peaks: Vec::with_capacity(HEARTBEAT_LOG_ITEMS),
            #[cfg(debug_assertions)]
            heartbeat_device_ids: Vec::with_capacity(HEARTBEAT_LOG_ITEMS),
        }
    }

    /// Install the newest off-thread-built bundle, if one was published since
    /// the last buffer. すべて move / `Arc` clone / `mem::swap` — RT 上で
    /// alloc も free も起きない。schedule が載っている (= topology 変更)
    /// ときは `adopt_state_from` で DelayLine / FollowerSlot の走行状態を
    /// 旧 schedule から移送する (§5 D — off-thread では live 状態を持てない
    /// ため、install 時にポインタ swap で行う)。superseded 一式は recycle
    /// ring で off-thread drop。
    pub(crate) fn refresh_bundle(&mut self) {
        // Drain the forward ring down to a single bundle. Skipping straight to
        // the newest is only sound for the snapshot fields; `schedule` is a
        // delta (`None` = 据え置き) なので、飛ばす bundle は捨てる前に
        // `supersede` で畳み込む (= 全 bundle を順に install したのと等価)。
        // 畳み込み後の残骸は recycle off-thread (`Drop` を callback で
        // 走らせない)。
        let mut newest: Option<RtBundle> = None;
        while let Ok(mut bundle) = self.bundle_rx.pop() {
            if let Some(skipped) = newest.take() {
                let _ = self.bundle_recycle_tx.push(bundle.supersede(skipped));
            }
            newest = Some(bundle);
        }
        let Some(mut new) = newest else {
            return;
        };

        // ---- swap in the new snapshot, collecting the old for recycling ----
        let old_song = std::mem::replace(&mut self.cached_song, new.song.take());
        let old_index = std::mem::replace(&mut self.song_index, new.song_index);
        self.song_bounds = new.song_bounds;
        let old_tempo = std::mem::replace(&mut self.tempo_map, new.tempo_map);
        if !new.reset_song_scoped_state {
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
        let retired_plan = new.mod_plan.take().map(|d| self.mod_tick.install(d));
        let retired_table = new
            .mod_phase_table
            .take()
            .and_then(|t| self.mod_tick.set_table(Some(t)));
        // follower の対応表は plan / schedule を載せた便に同梱されている。旧表は recycle へ。
        let retired_maps = new.follower_maps.take().map(|m| std::mem::replace(&mut self.follower_maps, m));

        // per-track scratch の成長便。**song と同じ便で届く**ので、この install の直後に走る render は
        // 必ず足りた状態で始まる。既存の行の走行状態を保ち、RT で確保も解放もしない
        // (`ScratchGrowth::install_into`)。押し出した Vec は recycle へ (drop は off-thread)。
        let retired_scratch = new.scratch_growth.take().map(|g| g.install_into(&mut self.scratch));
        // r.md #157: 試聴の計画が替わったら、前の試聴トラックで鳴っている和音を止める / 移った行へ移す
        // (新しい索引と、伸ばした scratch の後。旧計画は swap で `new` 側に居る)。
        crate::chord_audition::hand_over(
            &new.chord_audition,
            &self.chord_audition,
            &self.song_index,
            &mut self.scratch,
            !new.reset_song_scoped_state,
        );
        // ランチャーの行の器 / 伸びる telemetry 面。旧器・旧面は recycle へ。
        new.launcher_growth = new.launcher_growth.take().map(|g| self.launcher.install_growth(g));
        if let Some(plane) = new.plane.take() {
            new.plane = self.plane.replace(plane);
        }
        // r.md #156: 入力の受け皿と進行中の録音。押し出した物は recycle へ (解放は off-thread)。
        let retired_stage = new.input_stage.take().map(|s| std::mem::replace(&mut self.input_stage, s));
        let retired_take = self.take.install(new.audio_take.take());

        let mut old_schedule: Option<Schedule> = None;
        let mut retired_lines: Vec<Option<DelayLine>> = Vec::new();
        if let Some(mut sched) = new.schedule.take() {
            if new.reset_song_scoped_state {
                // 別 project。移送キー (track_id / ModSource::id) は Song
                // スコープの名前なので、引き継ぐと **別物同士が一致**して前
                // project の PDC リング音声 / follower envelope が新 project の
                // 頭に混ざる。新 schedule は compile 直後でゼロ初期化済みなので、
                // 移送を **やらない** ことがそのままリセットになる。schedule 外で生き続ける
                // per-track の input delay line は下の `install_input_delay_lines` が扱う。
                //
                // r.md #40: stretch engine の走行ストリームも Song スコープ。
                // `stream_key` (= audio source id) は project ごとに
                // 1 から再採番される名前なので、別 project の event が同じキーで
                // **引き当てに成功してしまう** (= 前 project のスペクトル状態を
                // 引き継いだ音が頭に混ざる)。 pool の実体は使い回すが、走行状態は
                // 捨てて必ず prime し直させる。 alloc / free 無し。
                for s in &mut self.scratch {
                    for engine in &mut s.stretch_engines {
                        engine.forget_stream();
                    }
                    // tape 位置 accumulator も同じ理由で無効化する
                    // (添字は track 内 schedule 順 = 位置キー)。
                    s.repitch_accum.fill(crate::audio_clip_renderer::TapeCursor::IDLE);
                }
                // r.md #129 §18-M: master Limiter の先読みリングも前 project の音を持っている
                // (schedule の外で生き続ける)。192kHz 換算のリングを 0 で埋めるだけで確保しない。
                self.master_limiter.reset();
            } else {
                // §5 D: 走行状態 (PDC ring / follower env) を stable key で移送。
                sched.adopt_state_from(&mut self.cached_schedule);
            }
            let old = std::mem::replace(&mut self.cached_schedule, sched);
            // r.md #131: 無効になった行は誰も書かないので、ここで 1 回だけ無音にする。
            crate::mixer::silence_disabled_rows(&mut self.scratch, &old.track_programs, &self.cached_schedule.track_programs);
            // 別 project のリングは、この曲にとって「走っていなかった」リング。
            let old_delays: &[u32] = if new.reset_song_scoped_state { &[] } else { &old.input_delay_per_track };
            crate::mixer::install_input_delay_lines(
                &mut self.scratch,
                old_delays,
                &self.cached_schedule.input_delay_per_track,
                &mut new.input_delay_replacements,
            );
            old_schedule = Some(old);
            retired_lines = std::mem::take(&mut new.input_delay_replacements);
        }

        // Recycle the superseded snapshot off the audio thread. The very first
        // install has no prior song and only tiny defaults (empty schedule /
        // default tempo map / empty map Arc), so this is a one-time trivial
        // drop at stream startup, not a steady-state RT free. If the recycle
        // ring is somehow full (a burst the receive loop hasn't drained — not
        // reachable with human-paced edits given the ring size), drop here as
        // a last resort rather than leak.
        let recycled = RtBundle {
            song: old_song,
            song_index: old_index,
            song_bounds: SongBounds::default(),
            tempo_map: old_tempo,
            schedule: old_schedule,
            reset_song_scoped_state: false,
            input_delay_replacements: retired_lines,
            scratch_growth: retired_scratch.map(|rows| crate::mixer::ScratchGrowth { base: 0, rows }),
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
        };
        let _ = self.bundle_recycle_tx.push(recycled);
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

    /// 表示用のメーター面 (track peak / 鳴っているボイス / 内蔵 device の GR / master Limiter の GR) を
    /// publish する。 同じ走査で出す = 同じ buffer の値だと保証される。 Atomic store のみ (RT 安全)。
    ///
    /// トラックは **track id を添えて** 曲の順に並べる (読み手は id で引く、不変条件 1)。
    ///
    /// ボイス (r.md #117、 変調ラックの per-voice カーソル用) は chain の **最初の** plugin の
    /// ボイス表 = この track の MIDI 入力 (Selector で別 chain に居ても同じ MIDI を受ける)。
    /// plugin が無ければ空。
    ///
    /// GR (r.md #129 §11.1) は **この buffer で処理した program** (`track_programs[..n_tracks]` と master)
    /// の `meter` 付き内蔵 device だけから出す = 処理していない program の GR が前の値のまま残らない。
    /// slot の並びは compile 順で、読み手は device id で引く (不変条件 1)。
    fn publish_meters(&self, slot: &ProjectTelemetry, song: &Song, n_tracks: usize) {
        slot.set_master_limiter_gr_db(self.master_limiter.gain_reduction_db());
        let Some(plane) = self.plane.as_deref() else {
            return;
        };
        let programs = &self.cached_schedule;
        let gr = programs
            .track_programs
            .iter()
            .take(n_tracks)
            .chain(std::iter::once(&programs.master_program))
            .flat_map(|p| p.natives.iter())
            .filter(|ns| ns.meter)
            .map(|ns| (ns.device_id, ns.gr_db));
        plane.publish_native_meters(gr);
        let tracks = song.tracks.iter().zip(&self.scratch).take(n_tracks).enumerate().map(|(i, (t, tr))| {
            let voices = programs
                .track_programs
                .get(i)
                .and_then(|p| p.voices.first())
                .into_iter()
                .flat_map(|vt| vt.iter())
                .map(|v| common::audio_bridge::VoiceSnapshot {
                    on_beat: v.on_beat,
                    on_secs: v.on_secs,
                    off_secs: v.off_secs,
                });
            (t.id, tr.peak_l, tr.peak_r, voices)
        });
        plane.publish_tracks(tracks);
    }

    /// メーター面を空にする (park の直前 = 再生も録音もしていないので publish を止める)。無いと GUI は
    /// 最後の値を読み続け、止まったメーターが点いたまま凍る。
    pub fn clear_meters(&self, slot: &ProjectTelemetry) {
        slot.set_master_limiter_gr_db(0.0);
        if let Some(plane) = self.plane.as_deref() {
            plane.clear_meters();
        }
    }

    /// r.md #89: この buffer が踏む制御刻みを回して、値面と transport を解く。
    ///
    /// envelope follower の値は `ModRuntime::set_follower` 経由でしか `tick` に
    /// 渡らない (plan の slot 順と `Song::mod_sources` の位置順の取り違えを型で
    /// 防ぐ設計) ので、`follower_maps.env_of_slot` の写像で引いて渡す。
    ///
    /// 戻り値は buffer 頭の transport (`beat` / `bpm`)。
    fn run_mod_ticks(
        &mut self,
        song: &Song,
        playhead: u64,
        frames: u32,
        sample_rate: u32,
    ) -> common::mod_graph::PhaseMark {
        // install 直後 (plan 差し替え / 起動直後) は着地していないので、
        // まず現在位置で位相と transport を張る。
        if self.mod_tick.needs_locate() {
            self.mod_tick
                .locate(song, &self.song_index, playhead, self.playhead_beats, sample_rate);
        }
        let sched = &self.cached_schedule;
        let env_of = &self.follower_maps.env_of_slot;
        let follower_env = |plan_slot: u16, tick: i64| {
            match env_of.get(usize::from(plan_slot)).copied() {
                Some(i) if i != u16::MAX => sched
                    .follower_slots
                    .get(usize::from(i))
                    .map_or(0.0, |f| f.env_at_tick(tick)),
                _ => 0.0,
            }
        };
        // r.md #117: `Note` 起点のソースの最新ノート = 帰属トラックの device chain 入力で最後に
        // 鳴った note-on (`PerTrackState::latest_note`)。 slot → source → owner track → scratch。
        // Arc の clone は参照カウントの増減だけ (確保・解放なし)。
        let plan = std::sync::Arc::clone(&self.mod_tick.plan);
        let scratch = &self.scratch;
        let note_anchor = |plan_slot: u16| -> Option<common::mod_graph::NoteAnchor> {
            let idx = plan.nodes.get(usize::from(plan_slot))?.owner_track_index?;
            scratch.get(idx as usize)?.state.latest_note
        };
        self.mod_tick
            .run_buffer(song, &self.song_index, playhead, frames, sample_rate, follower_env, note_anchor)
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

    /// GUI からの seek 要求と Play / Stop の要求を消費して `self.playing` を
    /// 更新する。`render_buffer` の**あらゆる早期 return より先に**呼ぶこと
    /// (r.md #51 — count-in 中 / 書き出し中に要求を溜めたまま return すると、
    /// 溜まった Play がずっと後になって勝手に発火する)。
    ///
    /// seek を audio thread 単独 writer として `playhead` に反映するのも
    /// ここ。IPC スレッドが `playhead` を直接書くと、buffer 末の advance store と
    /// 同一 atomic を別スレッドから書く race になり、Stop 直後 (in-flight buffer が
    /// まだ playing で advance する瞬間) に開始位置への巻き戻しが上書きされて
    /// 停止位置から再生されてしまう。`swap` で消費する (多重要求は last-wins)。
    fn consume_transport_requests(&mut self) {
        let shared = Arc::clone(&self.shared);
        let pending_seek = shared.pending_seek.swap(NO_PENDING_SEEK, Ordering::AcqRel);
        if pending_seek != NO_PENDING_SEEK {
            shared.playhead.store(pending_seek, Ordering::Release);
            // 飛び先には「今鳴っている note の Off」が無い。sequencer は Off が
            // 当該 buffer 窓に入るときだけ emit する (`collect_events_for_buffer`)
            // ので、跳び越した Off は二度と出ず note が鳴り続ける。再生中の seek
            // (`R` = 選択範囲ループ / ルーラークリック / `f` / Home / End) は全部
            // ここを通るので、Stop / loop wrap と同じ flush をこの経路でも通す。
            self.queue_all_notes_off();
        }

        // Play / Stop edge handling. On Play, restart playhead and clear
        // active notes. On Stop, queue offs at frame 0 of the next buffer
        // so plugins drain cleanly.
        let desired = PlaybackCommand::from_u8(shared.playback.load(Ordering::Acquire));
        match (self.playing, desired) {
            (false, cmd @ (PlaybackCommand::Play | PlaybackCommand::PlayContinue)) => {
                self.playing = true;
                // r.md #87 §1.4: 再生の起点は **ユーザーが最後に撃った状態**
                // (`Track.launcher` / `AutomationLane.launcher`)。フォローアクションで
                // 移った先は走行状態にしか無いので、停止 → 再生で同じセルが鳴り直す。
                // r.md #118: 「停止位置から続ける」 は撃ち直さない — 走行状態 (`launch_beat`)
                // は停止中も残っていて、seek ぶんは `on_transport_jump` が平行移動済みなので、
                // 止まったときの位相のまま続く。
                if cmd == PlaybackCommand::Play {
                    self.launcher.arm_reseed();
                }
                // Play は **現在の playhead からそのまま再生する** (頭出しは
                // しない)。「どこから再生するか」「停止でどこへ戻すか」は GUI 側
                // が所有する (モデル A = Pro Tools / Ableton 流)。
                // `pending_offs` は捨てない: process される行は毎 buffer の頭で drain 済み (= 空) で、残っているのは
                // 実行から外れている行 (r.md #131 の読み込み待ち) の予約だけ。その行の plugin は凍った voice を持った
                // まま戻るので、捨てると読み込みの間に止めて再生し直した後 (預かった Play は確定と同じ event で出る) に
                // 鳴りっぱなしになる。
                for s in self.scratch.iter_mut() {
                    s.state.active_notes.clear();
                }
            }
            (true, PlaybackCommand::Stop) => {
                self.playing = false;
                // count-in は「再生中」の一形態なので、止めたら一緒に捨てる。
                // 残すと次に Play したとき、頼んでいない count-in が鳴る。
                shared.preroll_remaining_samples.store(0, Ordering::Release);
                shared.preroll_total_samples.store(0, Ordering::Release);
                self.queue_all_notes_off();
            }
            _ => {}
        }
    }

    /// 鳴っている全 note を「次の drain (= 各 track の process 冒頭、frame 0)」で
    /// 出す NoteOff として予約し、追跡集合を空にする。
    ///
    /// **stuck note を防ぐ 3 経路 (Stop / loop wrap / seek) が共有する唯一の口。**
    /// どれか 1 つで漏らすと、跳び越された Off が二度と emit されず note が
    /// 鳴り続ける (`pending_offs` を積む処理を各所に手写しすると必ずどれかが
    /// 漏れるので、増やすときもここを呼ぶこと)。
    ///
    /// RT-safe: `pending_offs` は `process_track_owned` の冒頭で毎 buffer drain +
    /// clear され、この関数はどれも buffer 冒頭 (`consume_transport_requests`) か
    /// buffer 末 (loop wrap) で呼ばれるので push 時点では空。`active_notes` (発音台帳) は
    /// `note_ledger::MAX_SOUNDING` (= `PerTrackState::with_capacity` の確保量) でクランプ
    /// 済みなので、push で再確保しない。
    fn queue_all_notes_off(&mut self) {
        crate::mixer::queue_all_notes_off(&mut self.scratch);
    }

    /// 鍵盤プレビューを該当 track の `pending_preview` に積む。capacity 上限で
    /// guard し RT での realloc を避ける (`push_note_on` と同じ「溢れたら drop」方針)。
    fn push_preview(&mut self, track: usize, ev: NoteTransition) {
        if let Some(s) = self.scratch.get_mut(track) {
            let pp = &mut s.state.pending_preview;
            if pp.len() < pp.capacity() {
                pp.push(ev);
            }
        }
    }

    /// r.md #156: オーディオ入力の録音に、この block を伝える ([`TakeDrive::observe`])。`live` = この block は
    /// 録音中か、`playhead` = block 先頭の曲の位置。拍は `playhead_beats` (呼ぶ前に block 頭の値にしておく)。
    fn observe_take(&mut self, live: bool, playhead: u64, io: crate::device::input::DeviceIo<'_>, frames: usize) {
        self.take.observe(TakeBlock {
            live,
            playhead,
            beat: self.playhead_beats,
            out_frame: io.out_frame,
            frames: frames as u32,
            latency: io.input_latency_frames.saturating_add(io.output_latency_frames),
            pdc: self.cached_schedule.master_latency_samples,
        });
    }

    /// 「今このプロジェクトは走っているか (count-in 込み)」 — デバイスの idle park 判定用。
    #[must_use]
    pub fn is_rolling(&self) -> bool {
        self.playing || self.shared.preroll_remaining_samples.load(Ordering::Acquire) > 0
    }

    /// 1 buffer の前段: bundle の install、stretch pool の取り込み、transport 要求の
    /// 消費、走行状態の publish。**書き出し gate より前に、全 project について**呼ぶ
    /// (r.md #51 — 要求を溜めたまま return すると溜まった Play が後で勝手に発火する)。
    fn begin_buffer(&mut self) {
        // Install the newest off-thread snapshot (song / schedule /
        // plugin_refs) before the dispatch starts.
        self.refresh_bundle();
        // r.md #40: audio clip renderer snapshot を load する前に stretch engine
        // pool を取り込む (publish 側は pool → schedule の順で出す)。
        self.refresh_stretch_pools();
        // r.md #87: 「停止中に撃ったか」は **transport 要求を消費する前**の状態でしか
        // 分からない (`render_buffer` の doc)。
        self.was_playing = self.playing;
        self.consume_transport_requests();
        let recording_requested = self.shared.recording_requested.load(Ordering::Acquire);
        let preroll = self.shared.preroll_remaining_samples.load(Ordering::Acquire);
        // GUI はこの 3 つを観測して transport 表示と録音セッションを決める
        // (GUI 側に「Play を送った記憶」を持たせない = 状態の所有者は engine)。
        // count-in を止めたときの 0 もここで必ず伝わる (count-in ブロックの中だけで
        // mirror していると、停止で捨てた preroll が GUI 側に残る)。publish は回の終わりに
        // `DeviceRt` が再生位置と一緒に行う (`TransportOut`)。
        let now = &mut self.transport_out.now;
        now.playing = self.playing;
        now.recording_live = recording_requested && self.playing && preroll == 0;
        now.preroll = preroll;
    }

    /// Render `frames` of this project's master into `bus_l/r`. Transport 状態を
    /// 進め、live/export 共通の `render_master_buffer` で描画し、metronome
    /// (monitoring 専用) を重ね、meters / mod scalars を publish する。
    /// [`Self::begin_buffer`] の後に呼ぶ。
    fn render_buffer(
        &mut self,
        ctx: DeviceCtx<'_>,
        slot: &ProjectTelemetry,
        sample_rate: u32,
        frames: usize,
    ) {
        let song_snapshot = self.cached_song.clone();
        self.last_sample_rate = sample_rate;
        let n = frames;
        self.bus_l[..n].fill(0.0);
        self.bus_r[..n].fill(0.0);

        // Snapshot the transport-state atomics once for the whole buffer so
        // every step below sees a single consistent view (loop wrap /
        // metronome gate). Loading each atomic at multiple call sites could
        // otherwise observe a mid-buffer flip and produce an internally
        // inconsistent buffer.
        //
        // ループ状態は 3 値まとめた 1 つの値 (bundle 由来) を copy-out する (buffer 途中で
        // ON/OFF と範囲が食い違って見えない)。
        let loop_region = self.loop_region;
        let looping = loop_region.enabled;
        let metronome_enabled = self.shared.metronome_enabled.load(Ordering::Acquire);
        // r.md #87: グローバルローンチ量子化。**SSoT は `Song`** — セルの量子化が
        // `Global` のとき「いつ鳴り始めるか」がこれで決まり、書き出す音が変わるので
        // 曲の一部 (計画書 Q9 / Q10)。buffer 頭で 1 回だけ読む (行ごとに読むと、
        // 同じ buffer 内で行ごとに別の格子へ発火しうる)。
        let global_launch_quantize = song_snapshot
            .as_ref()
            .map(|s| s.global_launch_quantize)
            .unwrap_or(common::model::DEFAULT_GLOBAL_LAUNCH_QUANTIZE);
        let was_playing = self.was_playing;
        let recording_requested = self.shared.recording_requested.load(Ordering::Acquire);
        let preroll = self.shared.preroll_remaining_samples.load(Ordering::Acquire);

        // Phase 7 B4 Step C: count-in モード — preroll > 0 なら通常 dispatch /
        // clip render を skip し、 metronome のみ render + preroll counter を
        // deduct + audio_bridge に mirror。 0 到達で通常再生に戻る。
        // count-in は「再生中」の一形態なので、Stop が届いていればここには来ない
        // (`begin_buffer` の `consume_transport_requests` が playing を落とし、
        // `preroll > 0 && self.playing` で弾かれる)。
        if preroll > 0 && self.playing {
            let total = self.shared.preroll_total_samples.load(Ordering::Acquire);
            let elapsed = total.saturating_sub(preroll);
            let bpm = song_snapshot
                .as_ref()
                .map(|s| s.bpm)
                .unwrap_or(120.0)
                .max(1.0);
            let tsig_num = i64::from(
                song_snapshot
                    .as_ref()
                    .map(|s| s.time_sig.0)
                    .unwrap_or(4)
                    .max(1),
            );
            if metronome_enabled {
                render_metronome(
                    &mut self.metronome_voice,
                    &mut self.bus_l[..n],
                    &mut self.bus_r[..n],
                    n,
                    // r.md #39: count-in の click も本再生と **同じ時間軸** に載せる。
                    // 補償しないと count-in 最終拍と曲 1 拍目の間隔だけが
                    // 「1 拍 + master_latency」に伸び、録音のダウンビートでつんのめる。
                    // 揃える相手は count-in 中の音ではなく直後に続く曲の click / 音。
                    elapsed as i64
                        - i64::from(self.cached_schedule.master_latency_samples),
                    sample_rate,
                    // count-in は曲の tempo map ではなく定テンポ (preroll 長も
                    // `bars * time_sig` 拍で決まっている)。
                    &crate::metronome::ClickGrid::Fixed { bpm },
                    tsig_num,
                );
            }
            let new_preroll = preroll.saturating_sub(n as u64);
            self.shared
                .preroll_remaining_samples
                .store(new_preroll, Ordering::Release);
            self.transport_out.now.preroll = new_preroll;
            // count-in 中のローンチ操作も溜めない (書き出し中と同じ理由)。
            self.launcher.clear_requests();
            // r.md #156: count-in の間に録音が取り消されたら、待っている録音を閉じる。
            self.observe_take(false, 0, ctx.io, n);
            return;
        }

        let playing = self.playing;

        let song_ref = song_snapshot.as_deref();
        let playhead = self.shared.playhead.load(Ordering::Acquire);

        // Phase 5 Step 5.2: seek 検出 + playhead_beats 同期。 前 buffer 末で
        // 記録した `last_known_playhead` と current playhead を比較し、 一致
        // していなければ (= IPC SeekTo / Play edge / loop wrap / 起動直後)
        // tempo map で正確に beat を逆算する (A10 r.md #8)。
        if playhead != self.last_known_playhead {
            // 跳びの起点は **前 buffer の末尾** (`last_known_playhead`)。`playhead_beats` は
            // 前 buffer の**頭**の拍 (song があるとき刻みが buffer 頭で解いた値のまま) なので、
            // それを起点にすると跳び量が 1 buffer ぶん多くなり、ランチャーの時計が
            // 毎回 1 buffer 遅れる (位相が ~10ms 繰り返す / フォローが 1 buffer 遅れる)。
            let prev_beats = self.tempo_map.samples_to_beat(self.last_known_playhead, sample_rate);
            self.playhead_beats = self.tempo_map.samples_to_beat(playhead, sample_rate);
            // r.md #87: 跳んだぶんだけランチャーの絶対拍も動かす (`on_transport_jump`
            // の doc — これが無いと seek の後にセルが 1 周無音になり、予約と
            // フォローアクションを跳び越して二度と発火しない)。
            self.launcher.on_transport_jump(self.playhead_beats - prev_beats);
            // r.md #89: 変調の位相も張り直す。積分 tier は位相表の breakpoint から
            // **同じ漸化式で**前進するので、曲頭から通しで再生したときと厳密に
            // 一致する (= どこから再生しても同じ位相)。
            self.locate_mod(song_ref, playhead, sample_rate);
        }
        // r.md #89: この buffer の変調と transport は**制御グリッド**で解く。
        // `ModTickRunner` が刻み (64 サンプル、絶対位置に整列) ごとに
        // `mod_graph::tick` を回し、`next_mark` の規則で拍とテンポを進める。
        // **ここで `playhead_beats += frames * bpm / (60·SR)` と自前に進めては
        // いけない** — `ModPhaseTable` / `locate` が同じ漸化式で位相を張るので、
        // 進め方が 1 つでもずれると「どこから再生しても同じ位相」が壊れる。
        let head_mark = match song_ref {
            Some(s) => self.run_mod_ticks(s, playhead, n as u32, sample_rate),
            None => common::mod_graph::PhaseMark {
                beat: self.playhead_beats,
                secs: 0.0,
                bpm: 120.0,
            },
        };
        // 刻みが解いた buffer 頭の拍。ここが以降の描画の SSoT。
        if song_ref.is_some() {
            self.playhead_beats = head_mark.beat;
        }
        // r.md #156: オーディオ入力の録音。この block が録音中かと、その先頭の曲の位置を伝える
        // (`recording_live` と同じ条件。count-in の block はここへ来ない)。
        self.observe_take(recording_requested && playing, playhead, ctx.io, n);
        // Phase 4 Step C-2: 「現在 recording 中の lane」 (bundle 由来、この buffer の間は差し替わらない)。
        let recording_lanes: &RecordingLanes = &self.recording_lanes;
        // 今 buffer の effective bpm を SongTempo lane から評価する。
        // song = None なら 120.0 default、 SongTempo lane 無しなら song.bpm。
        // 当該 buffer 内では tempo 定数として扱う (= sub-buffer の tempo
        // change は scope 外、 1 buffer = ~5..20ms なので user 体感には
        // 影響なし)。SongTempo lane が recording 中なら curve eval を skip し
        // `song.bpm` constant fallback を維持する (Volume / Pan と同 idiom)。
        let tempo_recording = recording_lanes.contains(&(
            common::model::MASTER_TRACK_ID,
            common::model::AutomationTarget::SongTempo,
        ));
        #[allow(clippy::cast_possible_truncation)]
        let current_bpm: f32 = match song_ref {
            // Tempo lane を録音中は curve eval を skip して constant fallback。
            Some(s) if tempo_recording => s.bpm,
            Some(_) => head_mark.bpm as f32,
            None => 120.0,
        };

        if let Some(song) = song_ref {
            // scratch は song と同じ便で本数ぶん届く (`RtBundle::scratch_growth`)。`min` は防御。
            let n_tracks = song.tracks.len().min(self.scratch.len());

            // PR6: audio clip renderer snapshot for this buffer (bundle 由来)。`self` が
            // 持ち続けるので、worker が dispatch の間ポインタで読んでも生きている。
            let audio_renderer: &AudioClipRenderer = &self.audio_clip_renderer;

            // r.md #87: 行ごとの時間軸を **dispatch より前に**確定させる
            // (worker はこのテーブルをポインタで読む)。予約の発火 / フォロー
            // アクション / セルのループ解決はすべてここで済む。
            let span = crate::launcher::runtime::BufferSpan::new(
                self.playhead_beats,
                current_bpm,
                sample_rate,
                n as u32,
            );
            // r.md #161: フォローアクションの全体 on/off は「聴き方」(Song の外)。書き出しはここを通らない。
            self.launcher.set_follow_enabled(self.shared.follow_actions_enabled.load(Ordering::Acquire));
            self.launcher.update(song, &self.song_index, span, global_launch_quantize, was_playing);

            // Global Sampler: 録音源が PreFx / PostFx tap なら、その track に
            // snapshot を要求する flag を render の前に立てる (この project が
            // 録音源のときだけ `ctx.sampler` が `Some`)。
            ctx.sampler_rt.arm_snapshot_flags(ctx.sampler, Some(&self.song_index), &mut self.scratch);
            // MIDI Capture の試聴: この buffer に入るノートを pending_preview へ
            // (シーケンスは bundle の snapshot field で届く = RT で ArcSwap を load しない)。
            ctx.sampler_rt.step_preview_sequence(
                self.key,
                self.preview_sequence.as_deref(),
                Some(&self.song_index),
                &mut self.scratch,
                ctx.frames_rendered,
                n,
            );

            // r.md #156: デバイス入力を project の受け皿へ写す (モニター / 入力メーターが要るトラックの分だけ)。
            // 入力を聞くのはアクティブなタブ (= scope の対象) だけ。
            let input = ctx.io.input;
            self.input_stage.fill(song, n, ctx.scope.is_some(), |ch| input.channel(ch));

            // r.md #129: この buffer の「聴き方・見方」(SC Listen / device scope / デバイス入力)。scope の対象の
            // project だけが見出しを同期して scope へ書く。
            let native_io = NativeIo {
                input: Some(&self.input_stage),
                chord_audition: Some(&self.chord_audition),
                ..native_io_for_buffer(
                    self.key,
                    self.shared.sc_listen_device.load(Ordering::Acquire),
                    std::array::from_fn(|k| self.shared.delta_devices[k].load(Ordering::Acquire)),
                    ctx.device_scope,
                    &self.device_scope_watch,
                )
            };

            // live/export 共通の単一 render 経路 (§5): dispatch → schedule →
            // master fx → master gain → master limiter。
            let master_gain = f32::from_bits(self.shared.master_gain.load(Ordering::Relaxed));
            let rendered = render_master_buffer(
                song,
                &self.song_index,
                &mut self.cached_schedule,
                &mut self.scratch,
                &self.plugin_refs,
                ctx.worker.map(|rig| &**rig),
                audio_renderer,
                &mut self.bus_l[..n],
                &mut self.bus_r[..n],
                sample_rate,
                n as u32,
                playing,
                loop_region,
                recording_lanes,
                current_bpm,
                self.playhead_beats,
                self.mod_tick.plane(),
                self.mod_tick.follower_drive(&self.follower_maps.cols, playhead),
                self.launcher.rows(),
                master_gain,
                &mut self.master_limiter,
                native_io,
            );
            // stall の窓が開いた: 生き残りが文脈を通して project の物を触っているので、この buffer の残り (scope /
            // sampler / metronome / transport) も含めて何もせず、窓が閉じるまで rig を持つ (`Self::window`)。
            if matches!(rendered, crate::audio_worker::PoolRun::InFlight(_)) {
                self.window = ctx.worker.cloned();
                return;
            }

            // 走行状態の GUI への publish は **transport を進めた後** (この関数の末尾)。
            // 理由は同所のコメントと [`crate::launcher::LauncherRuntime::publish`] の doc。

            // r.md #50: マスター出力サンプルを GUI のメーター解析リングへ流す
            // (アクティブなタブ = `SetScopeProject` の project だけ)。
            // **metronome click を重ねる前** に取るのがこのタップ位置の要点で、
            // これで「メーターの数値 = 書き出す WAV の数値」が構造的に一致する
            // (grill-me で確定した測定対象 = 曲の音だけ)。事前確保済み shmem への
            // store のみなので RT 安全 (確保・ロック・I/O 無し)。
            if let Some(scope) = ctx.scope {
                scope.write_block(&self.bus_l[..n], &self.bus_r[..n]);
            }

            // Global Sampler (`docs/plan_global_sampler.md` §3.2): 録音源をリングへ
            // 書き、そのあとで試聴音を bus に足す (試聴を再録しない)。scope と
            // 同じく metronome の前 = 曲の音だけ。事前確保済み shmem への store のみ。
            let transport = crate::sampler::BlockTransport {
                playing,
                playhead,
                playhead_beat: self.playhead_beats,
                bpm: current_bpm,
            };
            if let Some(rig) = ctx.sampler {
                ctx.sampler_rt.write_block(
                    rig,
                    Some(&self.song_index),
                    &self.scratch,
                    &self.bus_l,
                    &self.bus_r,
                    n,
                    transport,
                );
                ctx.sampler_rt
                    .mix_preview(rig, &mut self.bus_l[..n], &mut self.bus_r[..n], n);
            }

            // metronome click を bus に重ねる (monitoring 専用 — export
            // 経路には存在しない)。 master mix の最後に重ねる (= track の mute /
            // solo / volume / master fx の影響を受けない「常に聞こえる guide」)。
            //
            // r.md #39: click の参照位置から **master の PDC 遅延** を引く。 track の音は
            // 遅延プラグイン (linear-phase EQ 等) の分だけ遅れて master に届くのに、 click
            // だけ生の playhead で重ねると click が先行して拍の基準に使えなくなる
            // (REAPER / Ardour もメトロノームを遅延補償の対象にする)。 補償後の位置は曲頭
            // 付近で負になるので符号付きで渡す (0 クランプすると 1 拍目を毎 buffer 再 trigger
            // してしまう)。
            if playing && metronome_enabled {
                let tsig_num = i64::from(song.time_sig.0.max(1));
                let click_pos = playhead as i64
                    - i64::from(self.cached_schedule.master_latency_samples);
                render_metronome(
                    &mut self.metronome_voice,
                    &mut self.bus_l[..n],
                    &mut self.bus_r[..n],
                    n,
                    click_pos,
                    sample_rate,
                    // r.md #39: 拍境界は tempo map (SongTempo automation 積分済み) で
                    // 求める。瞬間 bpm × sample の等間隔グリッドだと、テンポ変更以降の
                    // click が clip / note (playhead_beats 基準) と別グリッドに載る。
                    &crate::metronome::ClickGrid::Song(&self.tempo_map),
                    tsig_num,
                );
            }

            // Publish per-track peak meters / native GR / limiter GR into the shared
            // AudioBridge so the GUI mixer strips animate. Atomic stores, RT-safe.
            // Tracks with effective_mute already have peak_l/r == 0.
            self.publish_meters(slot, song, n_tracks);

            // docs/plan_modulation.md §4.2 / r.md #89: 変調値面を GUI へ publish する。
            // 刻みが解いた buffer 頭の値をそのまま出す (GUI は 30Hz なので
            // 刻みの粒度は要らない)。値と id を組で書く seqlock なので、
            // GUI が「新しい id と古い値」を掴むことはない。Atomic store のみ。
            if let Some(plane) = self.plane.as_deref() {
                plane.publish_mod_plane(self.mod_tick.publish_plane());
            }

            // Debug-only heartbeat. RT 規約上 audio thread での tracing は
            // 望ましくないが、開発時に engine 状態を可視化できる利点が
            // 大きいので debug ビルド限定で残す。release では消える。
            // pre-allocated buffer (`heartbeat_*`) を `clear()+extend()` で
            // 再利用するので heap alloc は (capacity 内なら) 発生しない。
            #[cfg(debug_assertions)]
            {
                let sr = sample_rate as u64;
                if sr > 0
                    && playhead / sr != self.last_heartbeat_playhead / sr
                {
                    self.last_heartbeat_playhead = playhead;
                    let master_peak = self.bus_l[..n]
                        .iter()
                        .chain(self.bus_r[..n].iter())
                        .fold(0.0_f32, |a, &b| a.max(b.abs()));
                    // 容量 (`HEARTBEAT_LOG_ITEMS`) ぶんだけ積む — 本数に比例して RT で伸ばさない。
                    self.heartbeat_track_peaks.clear();
                    self.heartbeat_track_peaks.extend(
                        self.scratch
                            .iter()
                            .take(n_tracks.min(HEARTBEAT_LOG_ITEMS))
                            .map(|s| (s.peak_l, s.peak_r, s.effective_mute)),
                    );
                    self.heartbeat_device_ids.clear();
                    self.heartbeat_device_ids
                        .extend(self.plugin_refs.keys().copied().take(HEARTBEAT_LOG_ITEMS));
                    // r.md #16: 再生中 1 行/秒でログを埋める。 debug へ降格し
                    // (RUST_LOG=debug で復活)、 既定 (info) の dev ログには出さない。
                    tracing::debug!(
                        project = self.key.0,
                        playing,
                        playhead,
                        master_peak,
                        track_peaks = ?self.heartbeat_track_peaks,
                        device_ids = ?self.heartbeat_device_ids,
                        n_sync_slots = ctx.worker.map(|rig| rig.slots.len()).unwrap_or(0),
                        worker_pool = ctx.worker.is_some_and(|rig| rig.pool.is_some()),
                        audio_clip_n_events = audio_renderer.schedule.len(),
                        audio_clip_n_sources = audio_renderer.sources.len(),
                        "engine heartbeat"
                    );
                }
            }
        }

        // Playhead advance + auto-stop / loop wrap.
        if playing {
            let mut new_ph = playhead + n as u64;
            let song_bounds = self.song_bounds.samples;
            let active_end = if looping {
                effective_loop_bounds(song_ref, loop_region, sample_rate, &self.tempo_map, song_bounds).map(|(_, e)| e)
            } else {
                None
            };
            // テンポが動く曲は**鳴っている拍**で判定する。sample の端はテンポ表で換算した値で、表は変調を含まず
            // 1/16 拍より細かい段差も丸めるので、指定した拍から外れる。動かない曲は従来どおり sample で比べる。
            let rendered_beat =
                if self.tempo_map.varies() { self.mod_tick.beat_at_sample(new_ph, sample_rate) } else { None };
            let (loop_end_reached, song_has_ended) = match rendered_beat {
                Some(beat) => self.song_bounds.reached_at_beat(beat, loop_region, active_end.is_some()),
                None => (active_end.map(|end| new_ph >= end), ended_at(song_bounds, new_ph)),
            };
            // r.md #87: ランチャーが鳴っている間は曲末で止めない (上の doc)。
            let reached_end = reached_transport_end(
                recording_requested || self.launcher.any_cell_playing(),
                loop_end_reached,
                song_has_ended,
            );
            // r.md #89: `playhead_beats` は **刻みが進める** (この buffer の頭で
            // `ModTickRunner::run_buffer` が解いた値を入れてある)。ここで
            // buffer 単位に足し込むと、位相表と実演奏の拍軸が食い違う
            // (= シークすると変調の位相が飛ぶ)。song が無いときだけ、
            // 従来どおり buffer 定数で進める。
            let sr = sample_rate as f64;
            if sr > 0.0 && song_ref.is_none() {
                self.playhead_beats += n as f64 * f64::from(current_bpm) / (60.0 * sr);
            } else if song_ref.is_some()
                && let Some(end_beat) = self.mod_tick.beat_at_sample(new_ph, sample_rate)
            {
                // buffer **末** の拍 (刻みが解いた値)。次 buffer の頭で `run_buffer` が上書き
                // するので通常は使われないが、その間に LoadSong で plan が差し替わると
                // `locate` がこれを起点に張り直す。buffer 頭の拍のままだと張り直しのたびに
                // 1 buffer ぶん拍が遅れ、再生中に変調器を編集するたびに音が遅れて累積した。
                self.playhead_beats = end_beat;
            }
            if reached_end {
                self.queue_all_notes_off();
                let wrap_to = if looping {
                    effective_loop_bounds(song_ref, loop_region, sample_rate, &self.tempo_map, song_bounds).map(|(s, _)| s)
                } else {
                    None
                };
                if let Some(start) = wrap_to {
                    // 巻き戻しの起点は **この buffer の末尾** (`new_ph` = 進めた後の位置)。
                    // `playhead_beats` (buffer 頭の拍) を起点にすると跳び量が 1 buffer ぶん
                    // 多くなり、ランチャーの時計が周回ごとに 1 buffer 遅れて累積する。
                    let prev_beats = rendered_beat.unwrap_or_else(|| self.tempo_map.samples_to_beat(new_ph, sample_rate));
                    new_ph = start;
                    // A10 (r.md #8): loop start の beat も tempo map で正確に
                    // 逆算 (constant-bpm 線形推定は tempo automation 中の loop
                    // boundary でズレた)。
                    self.playhead_beats = self.tempo_map.samples_to_beat(new_ph, sample_rate);
                    // r.md #87: ループで巻き戻したぶん、ランチャーの絶対拍も戻す
                    // (セルの位相はループを跨いでも連続する)。
                    self.launcher.on_transport_jump(self.playhead_beats - prev_beats);
                    // r.md #89: 変調の位相も折返し位置で張り直す (seek と同じ扱い)。
                    self.locate_mod(song_ref, new_ph, sample_rate);
                } else {
                    self.playing = false;
                    self.shared
                        .playback
                        .store(PlaybackCommand::Stop as u8, Ordering::Release);
                }
            }
            self.shared.playhead.store(new_ph, Ordering::Release);
            self.last_known_playhead = new_ph;
        } else {
            // Stop 中は audio thread が playhead を advance しない。GUI からの
            // SeekTo は begin_buffer の pending_seek consume で (audio
            // thread 自身が) shared.playhead に反映済みなので、その値で
            // last_known_playhead を同期し、次 Play 開始時の seek 検出を
            // 誤発火させない。
            self.last_known_playhead = playhead;
        }

        // r.md #87: 走行状態 (鳴っているセル / 予約 / 進捗) を GUI へ publish。
        // `Song` には入れない (§1.4 — 遷移先を保存すると書き出しの再現性が壊れる)。
        //
        // **`shared.playhead` を store した後、同じ時間軸で publish する。**
        // GUI は `playhead` と publish 値 (`launch_beat`) を組にして `cell_phase` を
        // 解くので、2 つが別の時間軸を指した 1 フレームは位相が解けず、
        // **ランチャー行の映像 / 画像 / 字幕とピアノロールの再生線がまるごと消える**。
        // 以前は publish が buffer の中ほど、ループの巻き戻し
        // (`on_transport_jump`) と `playhead` の store が末尾にあったので、
        // ループ端の 1 buffer は必ず「playhead はループ先頭 / launch_beat は
        // 巻き戻し前の絶対拍」の組になっていた (30Hz の poll で数周に 1 回、
        // そのまま画面に出る)。
        if song_snapshot.is_some()
            && let Some(plane) = self.plane.as_deref()
        {
            self.launcher.publish(plane, self.playhead_beats);
        }

        // 伸びる telemetry 面を差し替えたら、**その面へ一式 publish し終えたここで** GUI へ id を知らせる。
        // install した瞬間に出すと、GUI はまだ 0 の面を「空の曲」として読み、変調値が 0 に跳ねランチャーの
        // 行が 1 フレーム消える。publish しない buffer (count-in / 書き出し中) の間は旧面の最後の値が見える。
        let plane_id = self.plane.as_deref().map_or(0, TelemetryPlane::id);
        if slot.plane_id() != plane_id {
            slot.set_plane_id(plane_id);
        }
    }
}

/// r.md #129: この buffer の [`NativeIo`] を組む。`device_scope` がある (= scope project の live 描画)
/// ときだけ scope を持ち、見出し表と違う slot の見出しを `(key, device id)` に書き換える
/// (見出しの書き手は scope project の render だけ)。確保・ロックなし (atomic store のみ)。
fn native_io_for_buffer<'a>(
    key: ProjectKey,
    sc_listen: u64,
    delta: [u64; common::model::MAX_DELTA_DEVICES],
    device_scope: Option<DeviceScopeCtx<'a>>,
    watch: &'a [u64; MAX_DEVICE_SCOPES],
) -> NativeIo<'a> {
    let scopes = device_scope.map(|ds| {
        for (k, (header, &id)) in ds.headers.iter_mut().zip(watch.iter()).enumerate() {
            if *header != (key, id) {
                ds.bridge.set_slot(k, key, id);
                *header = (key, id);
            }
        }
        DeviceScopeTap { bridge: ds.bridge, watch }
    });
    NativeIo { sc_listen, scopes, delta, input: None, chord_audition: None }
}

mod atomic_batch;
pub use atomic_batch::{AtomicBatch, BatchGate, BatchItem};
mod device_rt;
pub use device_rt::DeviceRt;
mod transport_out;
pub use transport_out::TransportOut;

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
        lat.insert(LATENT_DEVICE_ID, LATENT_SAMPLES);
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
            0,
            common::protocol::RenderScope::Mix,
        )
        .unwrap();
        RtBundle {
            song: Some(Arc::clone(song)),
            song_index: Arc::new(SongIndex::build(song)),
            song_bounds: SongBounds::of(Some(song), 48_000, &common::tempo_map::TempoMap::from_song(song)),
            tempo_map: Arc::new(common::tempo_map::TempoMap::from_song(song)),
            input_delay_replacements: crate::project_ctl::build_input_delay_replacements(&schedule),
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
            input_delay_replacements: Vec::new(),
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
        assert_eq!(
            local.cached_schedule.input_delay_per_track.len(),
            4,
            "schedule と同じ bundle 由来の topology 派生データも追従する"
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
            local.cached_schedule.input_delay_per_track.len(),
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
            line.step_in_place(&mut l, &mut r, 4);
        }

        // 同一 topology の再 compile (LoadSong 相当) を publish。
        bundle_tx.push(make_bundle(&s1)).unwrap();
        local.refresh_bundle();

        // 新 schedule の line が旧状態を引き継いでいる: さらに 3 sample 流すと
        // 遅延 4 の ring から最初に注入した値が出てくる (リセットなら 0)。
        let line = &mut local.cached_schedule.delay_lines[0];
        let mut l = [0.0f32; 3];
        let mut r = [0.0f32; 3];
        line.step_in_place(&mut l, &mut r, 4);
        assert_eq!(l[1], 1.0, "adopted ring must carry the pre-swap history");
        assert_eq!(l[2], 2.0);
    }

    /// per-track の入力遅延線は先回りで確保しない (`docs/plan_unbounded_tracks.md` §2.2)。sidechain の
    /// 補償が要る track の線だけが schedule と同じ便で届き、補償量ぶん遅らせられる容量で据わる。
    #[test]
    fn sidechain_input_delay_line_arrives_with_the_schedule() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        let mut s = Song::default();
        s.tracks.push(latent_track(1));
        let mut dest = track(2);
        dest.devices = vec![common::model::Device::Native(common::model::NativeDevice {
            aux_input: Some(common::model::AuxInputRoute::post_fader(1)),
            ..common::model::NativeDevice::new_added(common::model::NativeKind::Comp, 20, 1)
        })];
        s.tracks.push(dest);
        s.tracks.push(track(3));
        let s = Arc::new(s);
        bundle_tx.push(make_bundle(&s)).unwrap();
        local.refresh_bundle();

        assert_eq!(local.cached_schedule.input_delay_per_track, vec![0, LATENT_SAMPLES, 0]);
        let caps: Vec<usize> = local.scratch.iter().map(|t| t.input_delay_line.capacity()).collect();
        assert_eq!(caps, vec![0, LATENT_SAMPLES as usize + 1, 0]);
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
            line.step_in_place(&mut l, &mut r, 4);
        }
        // 別 project の LoadSong 相当。
        bundle_tx.push(make_bundle_with_reset(&s1, true)).unwrap();
        local.refresh_bundle();

        let line = &mut local.cached_schedule.delay_lines[0];
        let mut l = [0.0f32; 3];
        let mut r = [0.0f32; 3];
        line.step_in_place(&mut l, &mut r, 4);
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
            line.step_in_place(&mut l, &mut r, 4);
        }

        // project 切替の LoadSong の直後に値のみ更新 (OpenPluginShmem 相当) が
        // 同一バッファ周期で積まれる — 実際に曲を開くと必ず起きる並び。
        bundle_tx.push(make_bundle_with_reset(&s1, true)).unwrap();
        bundle_tx.push(value_only(&s1)).unwrap();
        local.refresh_bundle();

        let line = &mut local.cached_schedule.delay_lines[0];
        let mut l = [0.0f32; 3];
        let mut r = [0.0f32; 3];
        line.step_in_place(&mut l, &mut r, 4);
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

    /// r.md #131: 無効にしたトラックの行は誰も書かない (手も op も無い) ので、schedule を差し込む瞬間に
    /// 1 回だけ無音にする — メーター / Global Sampler が前の音を読み続けない。有効な行は触らない。
    /// 発音台帳も捨てる (plugin は host から降りるので、有効に戻したときに跨いでいる note を追い直す)。
    #[test]
    fn 無効にしたトラックの_scratch_は差し込みで無音になる() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        let mut song = Song { tracks: vec![track(1), track(2)], ..Song::default() };
        bundle_tx.push(make_bundle(&Arc::new(song.clone()))).unwrap();
        local.refresh_bundle();
        for s in &mut local.scratch {
            s.track_l.fill(0.5);
            s.pre_fx_r.fill(0.25);
            s.pre_fader_l.fill(0.125);
            s.peak_l = 0.5;
            s.state.active_notes.note_on(1, 1, 60, 0);
        }

        song.set_tracks_enabled(&[1], false);
        bundle_tx.push(make_bundle(&Arc::new(song))).unwrap();
        local.refresh_bundle();

        let (off, on) = (&local.scratch[0], &local.scratch[1]);
        assert!(off.track_l.iter().chain(&off.pre_fx_r).chain(&off.pre_fader_l).all(|&x| x == 0.0));
        assert_eq!(off.peak_l, 0.0);
        assert!(off.state.active_notes.is_empty(), "無効にした行の台帳は空");
        assert!(on.track_l.iter().all(|&x| x == 0.5), "有効な行は触らない");
        assert_eq!(on.peak_l, 0.5);
        assert_eq!(on.state.active_notes.len(), 1, "有効な行の台帳は触らない");
    }

    /// r.md #131: 読み込み待ちで実行から外れた行は、**載ったままの plugin** (楽器) の voice が止まった時間の
    /// まま凍る。戻ったときに外れる前から鳴っていた音を必ず止める — 外れている間に来るはずだった note-off は
    /// 二度と出ないので、止めないと鳴りっぱなしになる。停止が同じ buffer に届いても (差し込みが transport
    /// より先)、読み込みの後の再生開始をまたいでも、止める予約は捨てない。
    #[test]
    fn 実行から外れた行で鳴っていた音は戻ったときに止める() {
        let song = Arc::new(Song { tracks: vec![latent_track(1), track(2)], ..Song::default() });
        let offs = |local: &ProjectRt| local.scratch[0].state.pending_offs.clone();
        for with_stop in [false, true] {
            let (mut local, mut bundle_tx, _recycle_rx) = harness();
            bundle_tx.push(make_bundle(&song)).unwrap();
            local.refresh_bundle();
            local.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
            local.consume_transport_requests();
            let voice = local.scratch[0].state.active_notes.note_on(7, 3, 60, 0).expect("voice");

            // 読み込み中の plugin を持つ行は外れる (同時に止めたなら停止も同じ buffer の頭で消費される)。
            bundle_tx.push(make_bundle_loading(&song, false, &[LATENT_DEVICE_ID])).unwrap();
            if with_stop {
                local.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
            }
            local.refresh_bundle();
            local.consume_transport_requests();
            assert_eq!(local.cached_schedule.track_programs[0].pass1_role, crate::graph::program::Pass1Role::Disabled);
            if with_stop {
                local.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
                local.consume_transport_requests();
            }

            // 読み込みが確定して戻る: 外れる前の音の note-off が frame 0 で出る予約のまま。
            bundle_tx.push(make_bundle(&song)).unwrap();
            local.refresh_bundle();
            assert_eq!(offs(&local), vec![(voice, 60)], "停止を挟む: {with_stop}");
            assert!(local.scratch[0].state.active_notes.is_empty());
        }
    }

    /// r.md #157: 再生中のコードの試聴の計画が差し替わったら、前の試聴トラックで鳴っている和音を始末する
    /// (鳴っている状態は行 = 位置が持ち、止める口は試聴トラックの行の `emit` と一括消音だけなので、差し替えで
    /// 誰も止めなくなっていた)。
    /// - 試聴トラックを 1 → 2 に替える: トラック 1 の行の次の buffer の頭で Off を出す。
    /// - 前にトラックを挿す: 試聴トラック 1 は行 1 へ移る。鳴っている状態も移り、同じ C を鳴らし直さない。
    /// - 試聴トラックを消す: 元の行で止める予約にする (楽器は居ないはずだが、知らない voice への Off は無害)。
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
            if plan.track_idx == u32::try_from(row).ok() {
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
        let offs = next_buffer(&mut local, 0, beat);
        assert!(offs.len() == 4 && offs.iter().all(|e| !e.0), "消えたトラックの和音は元の行で止める: {offs:?}");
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

    /// r.md #129 §11.1: GR 面は「この buffer で処理した program」の `meter` 付き device だけから出る
    /// (EQ 系は出ない / 処理していない track の GR は残らない)。**数に枠は無い** — 追加の Comp が何百あっても
    /// 全部 id 付きで届く (`docs/plan_unbounded_tracks.md` §2.6)。
    #[test]
    fn native_gr_is_published_by_id_from_processed_programs_only() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        let song = native_song(1);
        bundle_tx.push(make_bundle(&song)).unwrap();
        local.refresh_bundle();
        let sched = &mut local.cached_schedule;
        for p in sched.track_programs.iter_mut().chain(std::iter::once(&mut sched.master_program)) {
            for ns in &mut p.natives {
                ns.gr_db = -(ns.device_id as f32);
            }
        }
        let (bridge, slot, plane) = telemetry("processed", &song, &local.cached_schedule);
        local.plane = Some(Arc::clone(&plane));
        let t = bridge.project(slot);
        let mut out = Vec::new();
        local.publish_meters(t, &song, 2);
        assert!(plane.read_native_meters(&mut out));
        out.sort_by_key(|(id, _)| *id);
        assert_eq!(out, vec![(11, -11.0), (21, -21.0), (31, -31.0), (1000, -1000.0)]);
        local.publish_meters(t, &song, 1);
        assert!(plane.read_native_meters(&mut out));
        assert!(!out.iter().any(|(id, _)| *id == 21), "処理していない track 2 の GR は残らない: {out:?}");

        // 旧実装の枠 (256) を超える追加分があっても、全部届く。
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        let many = native_song(300);
        bundle_tx.push(make_bundle(&many)).unwrap();
        local.refresh_bundle();
        let (bridge, slot, plane) = telemetry("many", &many, &local.cached_schedule);
        local.plane = Some(Arc::clone(&plane));
        local.publish_meters(bridge.project(slot), &many, 2);
        assert!(plane.read_native_meters(&mut out));
        assert_eq!(out.len(), 300 + 3, "追加 300 + 組み込み (11 / 21 / 31)");
    }

    /// r.md #129 §11.2: scope project の buffer は見出し表と違う slot だけ見出しを書き換え、読み手は
    /// `(project, device id)` を見る。見出しが同じなら書き換えない (世代が進まない)。
    #[test]
    fn device_scope_headers_follow_the_watch_table() {
        let scope =
            DeviceScopeBridgeHandle::create(&format!("daw01_test_native_scope_{}", std::process::id())).unwrap();
        let mut headers = [(ProjectKey::NONE, 0); MAX_DEVICE_SCOPES];
        let mut watch = [0u64; MAX_DEVICE_SCOPES];
        watch[2] = 77;
        let io = native_io_for_buffer(
            ProjectKey(5),
            9,
            [0; common::model::MAX_DELTA_DEVICES],
            Some(DeviceScopeCtx { bridge: &scope, headers: &mut headers }),
            &watch,
        );
        assert_eq!(io.sc_listen, 9);
        assert!(io.scopes.is_some());
        assert_eq!(headers[2], (ProjectKey(5), 77));
        assert_eq!(headers[0], (ProjectKey(5), 0));
        let mut reader = common::device_scope_bridge::DeviceScopeReader::default();
        let mut frames = Vec::new();
        assert_eq!(reader.read(&scope, 2, &mut frames).map(|(p, d, _)| (p, d)), Some((ProjectKey(5), 77)));
        scope.write_block(2, &[0.25; 4], &[0.25; 4]);
        assert_eq!(reader.read(&scope, 2, &mut frames).map(|(_, _, o)| o.frames), Some(4));
        // 同じ watch でもう一度 → 見出しは変わらないので読み手のカーソルも続く。
        native_io_for_buffer(
            ProjectKey(5),
            0,
            [0; common::model::MAX_DELTA_DEVICES],
            Some(DeviceScopeCtx { bridge: &scope, headers: &mut headers }),
            &watch,
        );
        scope.write_block(2, &[0.5; 3], &[0.5; 3]);
        assert_eq!(reader.read(&scope, 2, &mut frames).map(|(_, _, o)| o.frames), Some(3));
        // scope project でなければ scope を持たない。
        assert!(native_io_for_buffer(ProjectKey(5), 0, [0; common::model::MAX_DELTA_DEVICES], None, &watch).scopes.is_none());
    }

    /// T12: GR 面の publish と device scope の見出し同期は RT で確保しない。
    #[cfg(feature = "rt-assert")]
    #[test]
    fn native_meter_publish_and_scope_header_sync_do_not_allocate() {
        let (mut local, mut bundle_tx, _recycle_rx) = harness();
        let song = native_song(3);
        bundle_tx.push(make_bundle(&song)).unwrap();
        local.refresh_bundle();
        let (bridge, slot, plane) = telemetry("rt", &song, &local.cached_schedule);
        local.plane = Some(plane);
        let t = bridge.project(slot);
        let scope = DeviceScopeBridgeHandle::create(&format!("daw01_test_native_rt_scope_{}", std::process::id())).unwrap();
        let mut headers = [(ProjectKey::NONE, 0); MAX_DEVICE_SCOPES];
        let (mut a, mut b) = ([0u64; MAX_DEVICE_SCOPES], [0u64; MAX_DEVICE_SCOPES]);
        a[0] = 12;
        b[0] = 32;
        b[5] = 12;
        assert_no_alloc::assert_no_alloc(|| {
            for i in 0..8 {
                local.publish_meters(t, &song, 2);
                let watch = if i % 2 == 0 { &a } else { &b };
                let io = native_io_for_buffer(
                    ProjectKey(1),
                    11,
                    [0; common::model::MAX_DELTA_DEVICES],
                    Some(DeviceScopeCtx { bridge: &scope, headers: &mut headers }),
                    watch,
                );
                assert!(io.scopes.is_some());
            }
        });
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
        shared: Arc<SharedState>,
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
            shared: Arc::new(SharedState::new()),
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
                    &HashMap::new(),
                    &crate::graph::LoadingDevices::new(),
                    48_000,
                    256,
                    common::protocol::RenderScope::Mix,
                )
                .unwrap(),
            ),
            reset_song_scoped_state: false,
            input_delay_replacements: Vec::new(),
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
                t.place_clip(Clip { start_beat: 64.0, length_beats: 4.0, content_id, ..Clip::default() });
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
            assert_eq!(r.dev.any_input_monitoring(), heard, "{case}");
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

    /// 1/16 拍の格子に乗らない段差ではテンポ表が約 500 サンプル (1 buffer の 2 倍) ずれる。
    /// 折り返しは表ではなく鳴っている拍で判定するので、端を越えた最初の buffer で巻き戻る。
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
                assert!((now - 8.0).abs() < 1e-3, "拍 8 へ戻る: {now}");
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
