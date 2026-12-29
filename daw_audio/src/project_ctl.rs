//! recv loop (IPC スレッド) 側の **project (= タブ) ごと**の制御
//! (`docs/plan_project_tabs.md` §3.3)。
//!
//! - [`ProjectCtl`]: 1 project の off-RT 状態 (共有面 / bundle publisher / recycle ring)。
//! - [`open_project`] / [`ProjectCtl::close`]: RT 側の slot ([`ProjectRt`]) を off-thread で
//!   作って / 外して配送する。
//! - [`handle_project_command`]: project 宛 `AudioCommand` の処理。`main.rs::recv_loop` は
//!   宛先の解決とデバイス全体のコマンドだけを持つ (不変条件 9 — `main.rs` の budget)。
//! - `LoadSong` に伴う audio clip renderer の publish と、background decode worker。

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use common::audio_bridge::{AudioBridgeHandle, PlaneCapacity, TelemetryPlane};
use common::device_scope_bridge::MAX_DEVICE_SCOPES;
use common::protocol::{AudioCommand, ProjectKey};
use common::song_index::SongIndex;
use common::timing::SongBounds;

use crate::engine::{
    self, BatchGate, BatchItem, EngineCommand, EngineCommandSender, EngineShared, PluginEntry,
    ProjectDelivery, ProjectRt, ProjectShared, RecordingLanes, RtBundle,
};
use crate::graph::{Schedule, compile_schedule, silent_schedule};
use crate::launcher::LauncherGrowth;
use crate::mod_plan_publish::{ModPhaseTableBuilder, ModPlanPublisher};
use crate::mod_tick::FollowerMaps;
use crate::{audio_clip_renderer, launcher, mixer, sampler, song_values, stretch_engine};

/// 伸びる telemetry 面の世代 (このプロセス内で単調増加 = 同じ名前を二度作らない、`crate::shmem` の命名契約)。
static PLANE_GENERATION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 面の作成を世代を変えて試す回数 (名前の衝突を避ける。`BundlePublisher::plane`)。
const PLANE_CREATE_ATTEMPTS: usize = 4;

/// project ごとの forward ring の深さ (RT が 1 buffer 遅れても人の編集速度では溢れない)。
const BUNDLE_RING_CAP: usize = 8;
/// project ごとの recycle ring の深さ。
const BUNDLE_RECYCLE_CAP: usize = 64;

/// A request for the background decode worker: fully (re)compile the audio
/// schedule for `song`, decoding any source not already cached in the live
/// renderer. `generation` is the schedule version at dispatch — the worker
/// drops its result if a newer `LoadSong` has bumped it, so a slow decode can't
/// clobber a fresher schedule (r.md #7 decode 再設計 B)。
pub struct DecodeJob {
    pub project: Arc<ProjectShared>,
    pub song: Arc<common::model::Song>,
    /// `song` が届いた時点の表。今の表ではその後の曲で外れているかもしれず、書きかけの WAV を読みに行ってしまう。
    pub recordings: Arc<crate::recording_sources::RecordingSources>,
    pub project_dir: Option<std::path::PathBuf>,
    pub generation: u64,
}

/// Background decode worker loop. Owns a dedicated std::thread so large WAV
/// decodes never stall the tokio IPC receive loop. Coalesces queued jobs **per
/// project** to the newest (so a burst of imports doesn't decode intermediate
/// states), reuses already-decoded buffers from the live renderer, decodes only
/// the missing sources, and publishes the full renderer via `ArcSwap` — but only
/// while its generation is still current.
pub fn decode_worker_loop(rx: std::sync::mpsc::Receiver<DecodeJob>, session_sample_rate: u32) {
    while let Ok(first) = rx.recv() {
        // Coalesce to the newest queued song per project so a flurry of
        // imports/edits only decodes the final state, not every intermediate one.
        let mut jobs: Vec<DecodeJob> = vec![first];
        while let Ok(newer) = rx.try_recv() {
            jobs.retain(|j| j.project.key != newer.project.key);
            jobs.push(newer);
        }
        for job in jobs {
            if job.generation != job.project.schedule_generation.load(Ordering::Acquire) {
                continue; // superseded before we started
            }
            let prev = job.project.audio_clip_renderer.load(); // arch-lint: allow-arcswap-load (off-RT: decode worker)
            let prev_ref: &audio_clip_renderer::AudioClipRenderer = &prev;
            let full = audio_clip_renderer::compile_audio_schedule(
                &job.song,
                Some(prev_ref),
                &job.recordings,
                job.project_dir.as_deref(),
                session_sample_rate,
                true,
            );
            // Publish only if no newer schedule has landed while we decoded
            // (mutex-guarded so the generation check and the store are atomic).
            publish_audio_clip_schedule(&job.project, job.generation, full, session_sample_rate);
        }
    }
}

/// Publish a freshly compiled renderer for `generation`, but only if no newer
/// schedule has already been published. Serializes the receive loop's reuse-only
/// partial and the decode worker's full renderer through a mutex so a slow
/// decode for generation N can't clobber a newer N+1 that landed during the
/// decode (the bare `schedule_generation` re-check has a TOCTOU window between
/// its load and the `store`). Off the audio thread. RT へは次の [`RtBundle`] が同じ `Arc` を
/// 運ぶ (`load_song` は直後の publish、decode worker の差し替えは recv loop の housekeeping)。
pub(crate) fn publish_audio_clip_schedule(
    project: &ProjectShared,
    generation: u64,
    renderer: audio_clip_renderer::AudioClipRenderer,
    session_sample_rate: u32,
) {
    let mut last = project
        .last_published_generation
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if generation >= *last {
        // r.md #40: schedule を store する **前**に、その schedule が要求する
        // stretch engine を確保して配送する。 RT は buffer の頭で pool を drain
        // してから renderer snapshot を load するので、この順序で「新 schedule の
        // `engine_slot` に対応するエンジンが必ず居る」 が成立する。
        deliver_stretch_engines(project, &renderer, session_sample_rate);
        project.audio_clip_renderer.store(Arc::new(renderer));
        *last = generation;
    }
}

/// 新 schedule が要求する stretch engine のうち **不足分だけ**を確保して RT へ
/// 配送する (`ProjectShared::stretch_pool_tx`)。 pool は grow-only なので、
/// 既に走行中のエンジンには一切触らない (= 無関係な編集で発音中の clip が
/// prime し直しにならない)。 off-thread 専用 (1 個 ~1 MB の確保が走る)。
fn deliver_stretch_engines(
    project: &ProjectShared,
    renderer: &audio_clip_renderer::AudioClipRenderer,
    session_sample_rate: u32,
) {
    // RT が空にして返した配送便をここで捨てる (RT では free しない)。
    if let Ok(mut recycle) = project.stretch_pool_recycle_rx.lock() {
        while recycle.pop().is_ok() {}
    }

    let mut delivered = project
        .delivered_engines_per_track
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Ok(mut tx) = project.stretch_pool_tx.lock() else {
        return;
    };
    // RT 側 (= consumer) が居ないなら作っても捨てるだけ。 1 個 ~1 MB の確保を
    // publish のたびに空振りさせない。
    if tx.is_abandoned() {
        return;
    }
    // 1 回の publish = 1 便 (`StretchPoolDelivery` の doc)。配送済みの帳簿は push できてから進める。
    let mut per_track: Vec<(usize, Vec<stretch_engine::StretchEngine>)> = Vec::new();
    for (track_idx, &needed) in renderer.engines_per_track.iter().enumerate() {
        // `TrackScratch::stretch_engines` の予約容量が上限。 これを超えて配送すると
        // RT 側が取り込めず、「配送済み」 だけが進んで永久に足りない状態になる
        // (`assign_engine_slots` が同じ上限で彩色するので通常は届かない)。
        let needed = needed.min(
            u16::try_from(audio_clip_renderer::MAX_STRETCH_ENGINES_PER_TRACK).unwrap_or(u16::MAX),
        );
        if delivered.len() <= track_idx {
            delivered.resize(track_idx + 1, 0);
        }
        let have = delivered[track_idx];
        if needed <= have {
            continue;
        }
        let mut engines = Vec::with_capacity(usize::from(needed - have));
        for _ in have..needed {
            let Some(engine) = stretch_engine::StretchEngine::new(session_sample_rate) else {
                tracing::error!(track_idx, "stretch engine の確保に失敗 (OOM?)");
                break;
            };
            engines.push(engine);
        }
        if !engines.is_empty() {
            per_track.push((track_idx, engines));
        }
    }
    if per_track.is_empty() {
        return;
    }
    let added: Vec<(usize, u16)> =
        per_track.iter().map(|(i, e)| (*i, u16::try_from(e.len()).unwrap_or(u16::MAX))).collect();
    if tx.push(engine::StretchPoolDelivery { per_track }).is_err() {
        // ring 満杯 = RT が drain していない (停止中 / 起動前)。 次の publish で
        // 再送されるよう配送済みカウントは進めない。
        tracing::warn!("stretch engine pool ring full; 次の publish で再送");
        return;
    }
    for (track_idx, n) in added {
        delivered[track_idx] = delivered[track_idx].saturating_add(n);
    }
}

/// forward ring への bundle 送出 (drop-oldest 化)。 rtrb の producer は
/// consumer 側を追い出せないので、 ring full 時は新しい bundle を `parked` に
/// 退避し (旧 parked = superseded は **ここ (off-thread)** で drop)、 次の
/// 送出 / recv イテレーションで再 push する。 RT が正常に drain していれば
/// full は起きない — これは「RT が遅くても最新編集が最終的に必ず届く」保険
/// (plan §4: drop-newest でなく drop-oldest)。
pub struct BundlePublisher {
    tx: rtrb::Producer<RtBundle>,
    /// これまでに配送した per-track scratch の本数 (`RtBundle::scratch_growth`)。
    /// 増える方向にだけ動かす — 減らしても走行状態の移送が要るだけで得が無い。
    delivered_scratch: usize,
    /// これまでに配送したランチャーの器の容量 `(行数, 行群数)` (`RtBundle::launcher_growth`)。増える方向だけ。
    delivered_launcher: (usize, usize),
    /// 伸びる telemetry 面の名前の起点 (`AudioBridge` の os_id) と、今 RT へ渡してある面。
    plane_base: String,
    plane: Option<Arc<TelemetryPlane>>,
    /// 作れなかった面の要求 (同じ要求では作り直さない、[`Self::plane`])。
    plane_failed_for: Option<PlaneCapacity>,
    /// 直近の schedule compile で表示用の値を publish する内蔵 device の数 (面の容量の要求)。
    native_meters: u32,
    /// 直近の schedule compile の `follower_keys` (`FollowerMaps` を plan の差し替えに合わせて作り直す)。
    follower_keys: Vec<u32>,
    /// 直近の便に載せた audio clip renderer (ミラーの差し替えを検出する印。`Weak` なので中身は
    /// 延命しないが、確保は残るのでアドレスが別の renderer に再利用されることもない)。
    published_renderer: Weak<crate::audio_clip_renderer::AudioClipRenderer>,
    pub(crate) parked: Option<RtBundle>,
    /// r.md #89: クロス変調の評価計画の publish 状態 (内容が変わったときだけ載せる)。
    mod_plans: ModPlanPublisher,
    /// 直近の便の song から作った索引 / 曲の範囲 / テンポ表 ([`Self::song_derived`])。
    derived: Option<SongDerived>,
    /// r.md #159: 索引を作り直すたびに、鳴らすノートが前と同じトラック / セルの自分の和音を使い回す
    /// (`SongIndex::build_with`。編集のたび / フェーダーのドラッグ中は毎フレーム新しい song が来る)。
    own_chords: common::chord_follow::OwnChordsMemo,
    /// r.md #156: RT へ渡してある入力の受け皿の組 (`RtBundle::input_stage`)。
    delivered_input_plan: crate::graph::input_stage::InputPlan,
}

/// song 1 枚から作る、RT へ song と同じ便で届ける派生物。
#[derive(Clone)]
struct SongDerived {
    /// 作った元 (同じ `Arc` の再配送 = 同じ中身なので作り直さない)。
    song: Option<Arc<common::model::Song>>,
    sample_rate: u32,
    index: Arc<SongIndex>,
    bounds: SongBounds,
    tempo_map: Arc<common::tempo_map::TempoMap>,
}

impl BundlePublisher {
    /// `plane_base` = 伸びる telemetry 面の名前の起点 (`AudioBridgeHandle::os_id`)。
    pub fn new(tx: rtrb::Producer<RtBundle>, plane_base: &str) -> Self {
        Self {
            tx,
            delivered_scratch: 0,
            delivered_launcher: (0, 0),
            plane_base: plane_base.to_owned(),
            plane: None,
            plane_failed_for: None,
            native_meters: 0,
            follower_keys: Vec::new(),
            published_renderer: Weak::new(),
            parked: None,
            mod_plans: ModPlanPublisher::default(),
            derived: None,
            own_chords: common::chord_follow::OwnChordsMemo::default(),
            delivered_input_plan: Vec::new(),
        }
    }

    /// 差し替え便 (r.md #156): 曲の「オーディオ入力のトラックの組」が RT へ渡してある受け皿と違えば、作り直す
    /// (`RtBundle::input_stage`)。モニターの切り替えや録音待機では作り直さない (組に含めていない)。
    fn input_stage(&mut self, song: Option<&common::model::Song>) -> Option<crate::graph::input_stage::InputStage> {
        let plan = song.map(crate::graph::input_stage::input_plan).unwrap_or_default();
        if plan == self.delivered_input_plan {
            return None;
        }
        let stage = crate::graph::input_stage::InputStage::new(&plan, common::process_data::MAX_FRAMES);
        self.delivered_input_plan = plan;
        Some(stage)
    }

    /// `song` の索引 / 曲の範囲 / テンポ表。直近の便と同じ song (同じ `Arc`) なら作り直さずに共有する — 再配送
    /// (plugin の shmem を開いた / ループ範囲を変えた …) のたびに曲の大きさに比例する構築を繰り返さない。
    fn song_derived(&mut self, song: Option<&Arc<common::model::Song>>, sample_rate: u32) -> &SongDerived {
        let same_song = |d: &SongDerived| crate::engine::same_arc(d.song.as_ref(), song);
        match &mut self.derived {
            Some(d) if same_song(d) => {
                if d.sample_rate != sample_rate {
                    (d.sample_rate, d.bounds) = (sample_rate, SongBounds::of(song.map(|s| &**s), sample_rate, &d.tempo_map));
                }
            }
            slot => {
                let default_song = common::model::Song::default();
                let s = song.map_or(&default_song, |s| &**s);
                let tempo_map = Arc::new(common::tempo_map::TempoMap::from_song(s));
                let memo = &mut self.own_chords;
                *slot = Some(SongDerived {
                    song: song.cloned(),
                    sample_rate,
                    index: Arc::new(song.map_or_else(SongIndex::default, |s| SongIndex::build_with(s, memo))),
                    bounds: SongBounds::of(song.map(|s| &**s), sample_rate, &tempo_map),
                    tempo_map,
                });
            }
        }
        self.derived.as_ref().expect("直前に入れた")
    }

    /// 成長便: per-track scratch の **追加分の行** (`RtBundle::scratch_growth`)。
    fn scratch_growth(&mut self, tracks: usize) -> Option<mixer::ScratchGrowth> {
        if tracks <= self.delivered_scratch {
            return None;
        }
        let growth = mixer::ScratchGrowth::new(self.delivered_scratch, tracks);
        self.delivered_scratch = tracks;
        Some(growth)
    }

    /// 成長便: ランチャーの行の器 (行数か行群数が増えたときだけ、`RtBundle::launcher_growth`)。
    fn launcher_growth(&mut self, song: &common::model::Song) -> Option<LauncherGrowth> {
        let (rows, groups) = launcher::row_capacity(song);
        let (have_rows, have_groups) = self.delivered_launcher;
        if rows <= have_rows && groups <= have_groups {
            return None;
        }
        self.delivered_launcher = (rows.max(have_rows), groups.max(have_groups));
        Some(LauncherGrowth::with_capacity(self.delivered_launcher.0, self.delivered_launcher.1))
    }

    /// 差し替え便: 今の telemetry 面が `need` を収められなければ、2 冪に切り上げた容量で作り直す
    /// (`RtBundle::plane`)。作れなければ (shmem の作成失敗) 旧面のまま = 溢れた分が表示されないだけで
    /// 音には影響しない。
    ///
    /// 名前の衝突 (死んだ同じ pid の daw_audio が作った面を GUI がまだ開いている — 世代はプロセスごとに
    /// 1 から数える) は次の世代で作り直して避ける。それでも作れなかった要求は、同じ要求のまま作り直さない
    /// (publish は値だけの更新でも来るので、フェーダーを動かすたびに失敗を積まない)。
    fn plane(&mut self, need: PlaneCapacity) -> Option<Arc<TelemetryPlane>> {
        let have = self.plane.as_deref().map_or_else(PlaneCapacity::default, TelemetryPlane::capacity);
        if (self.plane.is_some() && have.covers(&need)) || self.plane_failed_for == Some(need) {
            return None;
        }
        let mut last_error = None;
        for _ in 0..PLANE_CREATE_ATTEMPTS {
            let generation = PLANE_GENERATION.fetch_add(1, Ordering::Relaxed).wrapping_add(1).max(1);
            let id = common::audio_bridge::plane_id(std::process::id(), generation);
            match TelemetryPlane::create(&self.plane_base, id, have.grown_for(&need)) {
                Ok(plane) => {
                    let plane = Arc::new(plane);
                    self.plane = Some(Arc::clone(&plane));
                    self.plane_failed_for = None;
                    return Some(plane);
                }
                Err(e) => last_error = Some(e),
            }
        }
        tracing::error!(error = ?last_error, ?need, "telemetry plane の作成に失敗 (メーター等が溢れた分は表示されない)");
        self.plane_failed_for = Some(need);
        None
    }

    /// parked bundle があれば ring へ再 push を試みる。
    pub fn flush(&mut self) {
        if let Some(bundle) = self.parked.take()
            && let Err(rtrb::PushError::Full(back)) = self.tx.push(bundle)
        {
            self.parked = Some(back);
        }
    }

    pub fn send(&mut self, mut bundle: RtBundle) {
        self.flush();
        // 旧 parked が ring に入れなかったら、newest を ring へ入れずに畳み込んで park し直す。flush の失敗と
        // newest の push の間に RT が drain すると **newest が旧 parked より先に** RT へ届き、delta
        // (`schedule` / 成長便の並び `ScratchGrowth::base`) の順序が逆転して、成長便の間が抜けたまま戻らない。
        // `schedule` は snapshot ではなく delta なので、捨てる前に `supersede` で newest へ畳み込む
        // (RT 側 `receive_bundles` の coalescing と同じ規約)。畳み込み後の残骸だけを drop する — off-thread。
        if let Some(older) = self.parked.take() {
            drop(bundle.supersede(older));
            self.parked = Some(bundle);
            return;
        }
        if let Err(rtrb::PushError::Full(newest)) = self.tx.push(bundle) {
            self.parked = Some(newest);
        }
    }
}

/// `publish_bundle` の topology 引数。 呼び出し側が意図を名前で述べる。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    /// 値のみの更新 (SetTrackVolume 等)。 schedule は載せない = RT は現行
    /// schedule (走行状態込み) を据え置く (§5 D: 値更新で `compile_schedule`
    /// を走らせない)。
    Unchanged,
    /// topology 変更 (LoadSong / 遅れの報告 / 読み込みの完了)。 schedule を off-thread
    /// で再 compile して載せる。
    ///
    /// `reset_song_scoped_state = true` は「このタブに別のファイルが読み込まれた」
    /// (`Song::project_id` が変わった) の意で、RT に走行状態 (PDC ring /
    /// follower envelope) を **引き継がず捨てさせる**。
    /// これらの移送キーは Song スコープの id なので project を跨ぐと別物同士が
    /// 一致してしまう。
    Recompile { reset_song_scoped_state: bool },
}

/// 1 project の off-RT 制御状態 (`docs/plan_project_tabs.md` §3.3)。
pub struct ProjectCtl {
    pub shared: Arc<ProjectShared>,
    pub publisher: BundlePublisher,
    /// RT が superseded にした bundle の戻り口 (`Drop` は housekeeping で off-thread)。
    pub bundle_recycle_rx: rtrb::Consumer<RtBundle>,
    /// MIDI Capture の試聴シーケンスの差し替え世代 (`sampler::PreviewSequence`)。
    pub preview_seq_generation: u64,
    /// 再生ループの状態 (`SetLoop`)。この 3 つは RT だけが読む「聴き方・見方」で、所有者は recv loop
    /// (IPC で書き、[`Self::snapshot_bundle`] が便に載せる)。off-RT の読者は居ないので共有面に置かない。
    pub loop_region: common::model::LoopRegion,
    /// 録音中の lane (`SetRecordingLanes`、別ファイルを開いたら空にする)。
    pub recording_lanes: Arc<RecordingLanes>,
    /// device scope の対象 (`SetDeviceScopes`、[`device_scope_watch`] で切り詰め済み)。
    pub device_scope_watch: [u64; MAX_DEVICE_SCOPES],
    /// transport 要求とランチャー操作の送り口 (`BeginAtomic` 〜 `EndAtomic` の括りを溜める)。
    pub atomic: BatchGate,
    /// r.md #156: 進行中のオーディオ入力の録音 (`StartAudioTakes`)。便で RT へ届ける。次の録音が来るまで
    /// 持ち続ける (終わった録音は RT 側で閉じていて、何もしない)。
    pub audio_take: Option<Arc<crate::audio_rec::TakeCtl>>,
    /// r.md #157: 再生中のコードの試聴 (`SetChordAudition`) の設定と計画。「聴き方」なので Song の外。
    pub chord_audition: crate::chord_audition::ChordAuditionCtl,
}

/// `SetDeviceScopes` の device id 列を slot 表にする: 0 と重複を除き、先頭 [`MAX_DEVICE_SCOPES`] 個まで。
///
/// **残った device は前の slot に据え置く** (`prev` = いまの表): 外れた device の slot だけを空け (0)、新しい
/// device は空いた slot へ入れる。詰め直すと、インスペクタのスクロールで上の EQ が外れるたびに下の見え続けている
/// EQ の slot が動き、slot の header が変わって読み手が積んだスペクトラムを捨てる (見えているのに途切れる)。
fn device_scope_watch(prev: &[u64; MAX_DEVICE_SCOPES], device_ids: &[u64]) -> [u64; MAX_DEVICE_SCOPES] {
    let mut wanted: Vec<u64> = Vec::with_capacity(MAX_DEVICE_SCOPES);
    for &id in device_ids {
        if wanted.len() == MAX_DEVICE_SCOPES {
            break;
        }
        if id != 0 && !wanted.contains(&id) {
            wanted.push(id);
        }
    }
    let mut watch = prev.map(|id| if wanted.contains(&id) { id } else { 0 });
    for id in wanted {
        if !watch.contains(&id)
            && let Some(free) = watch.iter_mut().find(|slot| **slot == 0)
        {
            *free = id;
        }
    }
    watch
}

impl ProjectCtl {
    pub fn key(&self) -> ProjectKey {
        self.shared.key
    }

    /// 今の snapshot 一式を載せた便 (delta は全部「据え置き」)。**RT が読む snapshot を集める唯一の口** —
    /// RT は共有面の `ArcSwap` を load しないので、RT に届けるものはここに足す。
    fn snapshot_bundle(&mut self, song: Option<Arc<common::model::Song>>, sample_rate: u32) -> RtBundle {
        // 索引と曲の範囲は song と必ず同じ便 (索引は位置で持つので、別の snapshot と組むと別の lane / device を指す)。
        let SongDerived { index: song_index, bounds: song_bounds, tempo_map, .. } =
            self.publisher.song_derived(song.as_ref(), sample_rate).clone();
        let audio_clip_renderer = self.shared.audio_clip_renderer.load_full(); // arch-lint: allow-arcswap-load (off-RT: RT へ送る便を組む)
        self.publisher.published_renderer = Arc::downgrade(&audio_clip_renderer);
        // r.md #157: 試聴の計画も song と同じ便 (コードの列は同じ snapshot の物)。
        let chord_audition = self.chord_audition.plan_for(song.as_ref());
        RtBundle {
            song,
            song_index,
            song_bounds,
            tempo_map,
            schedule: None,
            reset_song_scoped_state: false,
            scratch_growth: None,
            launcher_growth: None,
            plane: None,
            follower_maps: None,
            plugin_refs: self.shared.plugin_refs.load_full(), // arch-lint: allow-arcswap-load (off-RT: RT へ送る便を組む)
            preview_sequence: self.shared.preview_sequence.load_full(), // arch-lint: allow-arcswap-load (off-RT: RT へ送る便を組む)
            loop_region: self.loop_region,
            recording_lanes: Arc::clone(&self.recording_lanes),
            chord_audition,
            audio_clip_renderer,
            device_scope_watch: self.device_scope_watch,
            mod_plan: None,
            mod_phase_table: None,
            input_stage: None,
            audio_take: self.audio_take.clone(),
        }
    }

    /// 現在の snapshot 一式 ([`Self::snapshot_bundle`]) + `song` で `RtBundle` を組んで
    /// RT へ配送する。 `shared.song` mirror もここで更新する (off-thread 読者用)。
    pub fn publish_bundle(
        &mut self,
        song: Option<Arc<common::model::Song>>,
        sample_rate: u32,
        topology: Topology,
        phase_tables: &ModPhaseTableBuilder,
    ) {
        self.shared.song.store(song.clone());
        let schedule = (topology != Topology::Unchanged).then(|| {
            let mut sched = song.as_deref().map_or_else(Schedule::empty, |s| {
                let latencies = self.shared.device_latencies.load(); // arch-lint: allow-arcswap-load (off-RT: recv loop の compile)
                let loading = self.shared.loading_devices.load(); // arch-lint: allow-arcswap-load (off-RT: recv loop の compile)
                // 壊れた graph は謎の音ではなく無音として聴こえる方が診断しやすい。
                compile_schedule(s, &latencies, &loading, sample_rate, common::protocol::RenderScope::Mix).unwrap_or_else(|e| {
                    tracing::warn!(?e, project = self.shared.key.0, "graph compile failed; tracks go silent");
                    silent_schedule(s, &latencies, &loading, sample_rate)
                })
            });
            sched.hold_recorded(&self.recording_lanes);
            self.publisher.native_meters = u32::try_from(sched.native_meter_count()).unwrap_or(u32::MAX);
            self.publisher.follower_keys.clone_from(&sched.follower_keys);
            sched
        });
        // r.md #89: クロス変調の評価計画。`Song::mod_sources` / `mod_routings` /
        // automation lane から決まるので **値のみ更新でも変わりうる** (schedule と
        // 違って topology 限定ではない)。作るのは安いが、内容が変わっていないのに
        // 載せると RT が毎 buffer 位相を捨てて張り直すので、前回と同じなら載せない。
        let mod_plan = song.as_ref().and_then(|sg| self.publisher.mod_plans.build(sg, sample_rate));
        // 位相表は曲長ぶんの刻みループなので **必ず off-thread**。構築中は旧表 +
        // 閉形式シードで凌ぎ、完成したら housekeeping が次の便で載せる。
        // 積分が要らない曲は曲末も求めない (既存曲のコストはゼロ)。長さはこの便のテンポ表で引く (IPC スレッドで積分しない)。
        if let (Some(plan), Some(sg)) = (self.publisher.mod_plans.latest().cloned(), song.as_ref())
            && plan.needs_table()
        {
            let end_beat = common::timing::song_end_beat(sg);
            let length_secs = self.publisher.song_derived(Some(sg), sample_rate).tempo_map.beat_to_seconds(end_beat);
            if let Some(inputs) = self.publisher.mod_plans.stale_table(sg, sample_rate, length_secs) {
                phase_tables.request(self.shared.key, plan, inputs, length_secs);
            }
        }
        // follower の対応表は plan か schedule を載せる便に必ず同梱する (最新の組から作る)。
        let follower_maps = (schedule.is_some() || mod_plan.is_some()).then(|| {
            let fallback = common::mod_graph::ModPlan::default();
            let plan = self.publisher.mod_plans.latest().map_or(&fallback, |p| &**p);
            FollowerMaps::build(plan, &self.publisher.follower_keys)
        });
        // 器は **曲が要る分だけ** off-thread で確保して、song と同じ便で届ける
        // (`docs/plan_unbounded_tracks.md` §2 / §3 — 固定長の器に溢れた分を捨てない)。
        let (scratch_growth, launcher_growth, plane) = match song.as_deref() {
            Some(s) => {
                let need = PlaneCapacity {
                    tracks: u32::try_from(s.tracks.len()).unwrap_or(u32::MAX),
                    native_meters: self.publisher.native_meters,
                    mod_sources: u32::try_from(s.mod_sources.len()).unwrap_or(u32::MAX),
                    launcher_rows: u32::try_from(launcher::row_capacity(s).0).unwrap_or(u32::MAX),
                };
                (self.publisher.scratch_growth(s.tracks.len()), self.publisher.launcher_growth(s), self.publisher.plane(need))
            }
            None => (None, None, self.publisher.plane(PlaneCapacity::default())),
        };
        let input_stage = self.publisher.input_stage(song.as_deref());
        let bundle = RtBundle {
            input_stage,
            scratch_growth,
            launcher_growth,
            plane,
            follower_maps,
            schedule,
            mod_plan,
            reset_song_scoped_state: matches!(
                topology,
                Topology::Recompile {
                    reset_song_scoped_state: true
                }
            ),
            ..self.snapshot_bundle(song, sample_rate)
        };
        self.publisher.send(bundle);
    }

    /// `StartAudioTakes` (r.md #156): 録音を便に載せて RT へ届ける。前の録音が残っていれば閉じさせる。
    pub fn set_audio_take(
        &mut self,
        take: Arc<crate::audio_rec::TakeCtl>,
        sample_rate: u32,
        phase_tables: &ModPhaseTableBuilder,
    ) {
        if let Some(old) = self.audio_take.replace(take) {
            old.request_stop();
        }
        self.republish(sample_rate, phase_tables);
    }

    /// 録りながら鳴らすメモリを、素材 `source` の音として置く。仮のセルの載った曲が届く前に呼ぶ。
    pub fn add_recording(&self, source: common::model::AudioSourceId, request: &common::cell_take::CellTakeRequest, memory: Arc<crate::audio_source::TakeMemory>) {
        let cell = common::model::ClipKey { track_id: request.track_id, clip_id: request.clip_id };
        let table = self.shared.recording_sources.load(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
        self.shared.recording_sources.store(Arc::new(table.with(source, cell, memory)));
    }

    /// 載っている plugin の登録を全部外す (plugin host が居なくなった)。
    pub fn forget_plugins(&mut self, sample_rate: u32, phase_tables: &ModPhaseTableBuilder) {
        self.shared.plugin_refs.store(Arc::default());
        self.republish(sample_rate, phase_tables);
    }

    /// 現在の song をそのまま値のみ bundle で送り直す (mirror が変わったとき)。
    pub fn republish(
        &mut self,
        sample_rate: u32,
        phase_tables: &ModPhaseTableBuilder,
    ) {
        let song = self.shared.song.load_full(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
        self.publish_bundle(song, sample_rate, Topology::Unchanged, phase_tables);
    }

    /// Apply `f` to a clone of the current song and publish the result as a
    /// **値のみ** bundle (schedule 再 compile なし — §5 D)。 mixer-strip 変更は
    /// user-driven (slider drag rate) なので clone は IPC スレッドで許容。
    fn update_song_values<F>(
        &mut self,
        sample_rate: u32,
        phase_tables: &ModPhaseTableBuilder,
        f: F,
    ) where
        F: FnOnce(&mut common::model::Song),
    {
        let snapshot = self.shared.song.load(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
        let Some(song) = snapshot.as_deref() else {
            return;
        };
        let mut next = song.clone();
        f(&mut next);
        drop(snapshot);
        self.publish_bundle(
            Some(Arc::new(next)),
            sample_rate,
            Topology::Unchanged,
            phase_tables,
        );
    }

    /// 周期処理: RT が superseded にした bundle の drop、parked の再送、完成した
    /// 位相表と、decode worker が差し替えた audio clip renderer の配送。
    pub fn housekeeping(
        &mut self,
        sample_rate: u32,
        phase_tables: &ModPhaseTableBuilder,
        finished_table: Option<Arc<common::mod_graph::ModPhaseTable>>,
    ) {
        while let Ok(old) = self.bundle_recycle_rx.pop() {
            drop(old);
        }
        self.publisher.flush();
        // r.md #89: off-thread で張り終えた位相表を RT へ載せる (構築中は旧表 +
        // 閉形式シードで凌いでいる)。plan と別便なのは、表の構築が曲長ぶんの
        // 刻みループで、plan の配送を待たせたくないから (設計正本 §2.4)。
        if let Some(table) = finished_table {
            let song = self.shared.song.load_full(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
            // 位相表だけの便。scratch は `publish_bundle` が song と同じ便で運ぶ。
            let bundle = RtBundle { mod_phase_table: Some(table), ..self.snapshot_bundle(song, sample_rate) };
            self.publisher.send(bundle);
        }
        // decode worker が renderer のミラーを差し替えていたら、同じ `Arc` を RT へ送り直す
        // (RT はミラーを load しない)。
        let renderer_moved = !std::ptr::eq(
            self.publisher.published_renderer.as_ptr(),
            Arc::as_ptr(&self.shared.audio_clip_renderer.load()), // arch-lint: allow-arcswap-load (off-RT: recv loop)
        );
        if renderer_moved {
            self.republish(sample_rate, phase_tables);
        }
    }
}

/// `OpenProject`: 共有面 + RT slot を off-thread で作り、telemetry slot を claim して
/// RT へ配送する。`None` = slot 満杯 (`MAX_PROJECTS`)。既に開いている key は冪等。
pub fn open_project(
    key: ProjectKey,
    projects: &mut HashMap<ProjectKey, ProjectCtl>,
    engine_shared: &EngineShared,
    bridge: &AudioBridgeHandle,
    project_tx: &mut rtrb::Producer<ProjectDelivery>,
) -> bool {
    if projects.contains_key(&key) {
        tracing::info!(project = key.0, "OpenProject: already open (idempotent)");
        return true;
    }
    let Some(slot) = bridge.claim_project_slot(key) else {
        tracing::warn!(project = key.0, "OpenProject: no free telemetry slot (MAX_PROJECTS)");
        return false;
    };
    let (shared, pool_rx, pool_recycle_tx) = ProjectShared::new_with_stretch_rings(key, slot);
    let shared = Arc::new(shared);
    let (bundle_tx, bundle_rx) = rtrb::RingBuffer::<RtBundle>::new(BUNDLE_RING_CAP);
    let (bundle_recycle_tx, bundle_recycle_rx) =
        rtrb::RingBuffer::<RtBundle>::new(BUNDLE_RECYCLE_CAP);
    let rt = ProjectRt::new(
        common::process_data::MAX_FRAMES,
        Arc::clone(&shared),
        bundle_rx,
        bundle_recycle_tx,
        pool_rx,
        pool_recycle_tx,
    );
    let rt_renderer = Arc::clone(&rt.audio_clip_renderer);
    if project_tx.push(ProjectDelivery::Open(Box::new(rt))).is_err() {
        // ring 満杯 = RT が居ない / 詰まっている。slot を返して失敗にする。
        bridge.release_project_slot(slot);
        tracing::error!(project = key.0, "OpenProject: delivery ring full");
        return false;
    }
    let mut map = (**engine_shared.projects.load()).clone(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    map.insert(key, Arc::clone(&shared));
    engine_shared.projects.store(Arc::new(map));
    let mut publisher = BundlePublisher::new(bundle_tx, bridge.os_id());
    // RT は最初からミラーと同じ renderer を持っている (`ProjectRt::new`)。
    publisher.published_renderer = Arc::downgrade(&rt_renderer);
    projects.insert(
        key,
        ProjectCtl {
            shared,
            publisher,
            bundle_recycle_rx,
            preview_seq_generation: 0,
            loop_region: common::model::LoopRegion::default(),
            recording_lanes: Arc::new(RecordingLanes::new()),
            device_scope_watch: [0; MAX_DEVICE_SCOPES],
            atomic: BatchGate::default(),
            audio_take: None,
            chord_audition: crate::chord_audition::ChordAuditionCtl::default(),
        },
    );
    tracing::info!(project = key.0, slot, "project slot opened");
    true
}

/// `CloseProject`: RT から外す便を送り、off-RT ミラーから消す。RT が返した
/// `ProjectRt` は housekeeping ([`reap_closed_projects`]) が drop して telemetry slot を
/// 解放する (RT が書き終える前に slot を空けない)。
pub fn close_project(
    key: ProjectKey,
    projects: &mut HashMap<ProjectKey, ProjectCtl>,
    engine_shared: &EngineShared,
    project_tx: &mut rtrb::Producer<ProjectDelivery>,
) {
    let Some(ctl) = projects.remove(&key) else {
        tracing::debug!(project = key.0, "CloseProject: not open");
        return;
    };
    let mut map = (**engine_shared.projects.load()).clone(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    map.remove(&key);
    engine_shared.projects.store(Arc::new(map));
    if project_tx.push(ProjectDelivery::Close(key)).is_err() {
        tracing::error!(project = key.0, "CloseProject: delivery ring full");
    }
    // r.md #156: 録音の途中で閉じた。描画側はもう回らないので、書き手に待つのをやめさせる。
    if let Some(take) = &ctl.audio_take {
        take.request_stop();
    }
    // ctl (publisher / recycle ring) はここで drop。RT が持つ `ProjectRt` 側の
    // ring 片割れは abandoned になるだけで panic しない。
    drop(ctl);
    tracing::info!(project = key.0, "project slot closed");
}

/// RT が撤去した `ProjectRt` を off-thread で drop し、telemetry slot を解放する。
pub fn reap_closed_projects(
    project_recycle_rx: &mut rtrb::Consumer<Box<ProjectRt>>,
    bridge: &AudioBridgeHandle,
) {
    while let Ok(rt) = project_recycle_rx.pop() {
        let slot = rt.telemetry_slot;
        drop(rt);
        bridge.release_project_slot(slot);
    }
}

/// project 宛 `AudioCommand` の処理 (`main.rs::recv_loop` が宛先を解いてから呼ぶ)。
/// オフライン描画 (Export / Loudness / Bounce) は `offline_jobs` が別に受ける。
pub fn handle_project_command(
    ctl: &mut ProjectCtl,
    cmd: AudioCommand,
    session_sample_rate: u32,
    cmd_tx: &mut EngineCommandSender,
    decode_tx: &std::sync::mpsc::Sender<DecodeJob>,
    phase_tables: &ModPhaseTableBuilder,
) {
    let shared = Arc::clone(&ctl.shared);
    let key = shared.key;
    match cmd {
        // transport 要求は共有面へ直接書かず、command ring で audio thread へ渡す (`BatchGate`) —
        // ランチャー操作と同じ ring を通るので前後が決まり、括りの中身は同じ buffer で効く。
        // r.md #118: `PlayContinue` は launcher を再シードしない (engine 側で分岐)。
        AudioCommand::Play { preroll_samples, .. } => {
            tracing::info!(project = key.0, preroll_samples, "received Play");
            let play = match preroll_samples {
                0 => BatchItem::Playback(engine::PlaybackCommand::Play),
                n => BatchItem::PlayAfterCountIn(n),
            };
            ctl.atomic.submit(key, cmd_tx, play);
        }
        AudioCommand::CancelCountIn { .. } => {
            tracing::info!(project = key.0, "received CancelCountIn");
            ctl.atomic.submit(key, cmd_tx, BatchItem::CancelCountIn);
        }
        AudioCommand::PlayContinue { .. } => {
            tracing::info!(project = key.0, "received PlayContinue");
            ctl.atomic.submit(key, cmd_tx, BatchItem::Playback(engine::PlaybackCommand::PlayContinue));
        }
        AudioCommand::Stop { .. } => {
            tracing::info!(project = key.0, "received Stop");
            ctl.atomic.submit(key, cmd_tx, BatchItem::Playback(engine::PlaybackCommand::Stop));
        }
        AudioCommand::BeginAtomic { .. } => ctl.atomic.begin(key, cmd_tx),
        AudioCommand::EndAtomic { .. } => ctl.atomic.end(key, cmd_tx),
        AudioCommand::SetLoop { mut region, .. } => {
            // IPC は信頼境界。 NaN / 負値の拍位置は samples_per_beat 換算を
            // 壊すので載せる前に正規化する (LoadSong の sanitize_ranges と同旨)。
            region.sanitize();
            ctl.loop_region = region;
            ctl.republish(session_sample_rate, phase_tables);
        }
        AudioCommand::SeekTo { samples, .. } => {
            // playhead を IPC 受信スレッドから直接書かない。
            // audio thread も buffer 末で playhead を store するため、両者が
            // 同一 atomic を別スレッドから書く race になり、Stop 直後の開始
            // 位置への巻き戻しが in-flight buffer の advance に上書きされて
            // 停止位置から再生されるバグを生む。seek 要求は command ring で
            // audio thread へ渡し、audio thread が process_buffer 冒頭で
            // playhead に反映する (playhead の writer を audio
            // thread 単独に保つ)。ruler click / Stop 復帰の双方ともこの経路。
            ctl.atomic.submit(key, cmd_tx, BatchItem::Seek(samples));
            tracing::info!(project = key.0, samples, "received SeekTo");
        }
        AudioCommand::LoadSong { mut song, .. } => {
            load_song(ctl, &mut song, session_sample_rate, decode_tx, phase_tables);
        }
        AudioCommand::SetMasterGain { gain, .. } => {
            // render (`render_master_buffer`) が読む — live / export 共通。
            // +6 dB (amp 2.0) まで許可 (r.md #11、 GUI clamp と同 SSoT)。
            let clamped = gain.clamp(0.0, common::model::MAX_TRACK_GAIN);
            shared.master_gain.store(clamped.to_bits(), Ordering::Relaxed);
        }
        AudioCommand::SetDeviceLatency { device_id, samples, from_song, .. } => {
            set_device_latency(ctl, device_id, samples, from_song, session_sample_rate, phase_tables);
        }
        AudioCommand::SetDeviceTail { device_id, tail, .. } => {
            let mut tails = (**shared.device_tails.load()).clone(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
            tails.insert(device_id, tail);
            tails.retain(|_, tail| *tail != common::protocol::TailLength::Unknown);
            shared.device_tails.store(Arc::new(tails));
        }
        AudioCommand::SetLoadingDevices { device_ids, .. } => {
            set_loading_devices(ctl, device_ids.into_iter().collect(), session_sample_rate, phase_tables);
        }
        AudioCommand::OpenPluginShmem { device_id, shmem_id, token, .. } => {
            // v29: 配置 (どの track のどの位置か) は Song 側の
            // `PluginInstance::id` が SSoT なので、 ここでは device_id →
            // shmem の対応を登録するだけ。 map rebuild は off-thread
            // (snapshot-copy-mutate-publish)、 handle は entry が持つ
            // (旧 Box::leak の解消)。
            match common::process_data::ProcessDataHandle::open(&shmem_id) {
                Ok(handle) => {
                    let entry = Arc::new(PluginEntry::new(device_id, token, handle));
                    let mut map: engine::PluginRefs = (**shared.plugin_refs.load()).clone(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
                    map.insert(device_id, entry);
                    shared.plugin_refs.store(Arc::new(map));
                    ctl.republish(session_sample_rate, phase_tables);
                    tracing::info!(project = key.0, device_id, ?token, "plugin shmem registered");
                }
                Err(e) => {
                    tracing::error!(error = ?e, project = key.0, device_id, "failed to open plugin shmem");
                }
            }
        }
        AudioCommand::ClosePluginShmem { device_id, .. } => {
            let mut map: engine::PluginRefs = (**shared.plugin_refs.load()).clone(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
            let removed = map.remove(&device_id);
            shared.plugin_refs.store(Arc::new(map));
            ctl.republish(session_sample_rate, phase_tables);
            // 旧 entry (shmem mapping) は RT が新 bundle を install して
            // recycle が drain された時点で off-thread unmap される
            // (drain の上限は housekeeping のタイマが保証)。
            crate::hold_released_entry_for_test(removed);
            tracing::info!(project = key.0, device_id, "plugin shmem dropped");
        }
        // 値のみの Song 更新 (mixer strip / send / arm / bpm / 拍子)。
        // 宛先は安定 id、クランプと適用は `song_values::apply` が SSoT。
        // schedule は再 compile しない (§5 D) — RT は snapshot を live-read する。
        cmd @ (AudioCommand::SetTrackVolume { .. }
        | AudioCommand::SetTrackPan { .. }
        | AudioCommand::SetTrackMuted { .. }
        | AudioCommand::SetTrackSolo { .. }
        | AudioCommand::SetNativeDevice { .. }
        | AudioCommand::SetDeviceMix { .. }
        | AudioCommand::SetMasterLimiter { .. }
        | AudioCommand::SetTrackArmed { .. }
        | AudioCommand::SetSendGain { .. }
        | AudioCommand::SetSendEnabled { .. }
        | AudioCommand::SetChainGain { .. }
        | AudioCommand::SetChainPan { .. }
        | AudioCommand::SetChainMuted { .. }
        | AudioCommand::SetChainSolo { .. }
        | AudioCommand::SetParallelOutGain { .. }
        | AudioCommand::SetParallelGainMatch { .. }
        | AudioCommand::SetParallelSplitFreq { .. }
        | AudioCommand::SetParallelActiveChain { .. }
        | AudioCommand::SetParallelSelectorFade { .. }
        | AudioCommand::SetSongBpm { .. }
        | AudioCommand::SetSongTimeSigNumerator { .. }
        | AudioCommand::SetSongTranspose { .. }) => {
            ctl.update_song_values(session_sample_rate, phase_tables, |s| {
                song_values::apply(&cmd, s);
            });
        }
        // r.md #87: クリップランチャーの操作。発火の判断には Song が要るので
        // ここでは audio thread へ積むだけ (`launcher::ipc` が唯一の口)。
        cmd @ (AudioCommand::LaunchCell { .. }
        | AudioCommand::LaunchCellFrom { .. }
        | AudioCommand::LaunchScene { .. }
        | AudioCommand::RephaseLauncherRows { .. }
        | AudioCommand::StopRow { .. }
        | AudioCommand::StopAllRows { .. }
        | AudioCommand::SwitchRowToArranger { .. }
        | AudioCommand::SetRowRecording { .. }
        | AudioCommand::SwitchAllToArranger { .. }
        | AudioCommand::RecordCell { .. }
        | AudioCommand::CancelCellTake { .. }) => {
            if let Some(req) = launcher::ipc::request(&cmd) {
                ctl.atomic.submit(key, cmd_tx, BatchItem::Launch(req));
            }
        }
        // r.md #51: 録音セッションの開始 / 終了。曲末 auto-stop の抑止と `recording_live` の publish に使うだけで、
        // transport と count-in には触らない。
        AudioCommand::StartRecording { .. } => {
            shared.recording_requested.store(true, Ordering::Release);
            tracing::info!(project = key.0, "received StartRecording");
        }
        AudioCommand::StopRecording { .. } => {
            shared.recording_requested.store(false, Ordering::Release);
            // r.md #156: オーディオ入力の録音も終わり。描画側が次の block で取り込みの範囲を閉じる
            // (`recording_requested` の一瞬の上げ下げを RT が見逃しても閉じるよう、録音ごとの旗で伝える)。
            if let Some(take) = &ctl.audio_take {
                take.request_stop();
            }
            tracing::info!(project = key.0, "received StopRecording");
        }
        AudioCommand::SetMetronomeEnabled { enabled, .. } => {
            // GUI が transport bar の metronome toggle を切り替え。 audio thread は
            // 次 buffer から `Metronome::render` の有効無効を切り替える。
            shared.metronome_enabled.store(enabled, Ordering::Release);
        }
        // 鍵盤レーン click のプレビュー (gui_01 #055)。居ないトラック宛ては、描くときに誰も拾わない。
        AudioCommand::PreviewNoteOn { track_id, pitch, velocity, .. } => {
            let velocity = f64::from(velocity) / 127.0;
            cmd_tx.send(EngineCommand::PreviewNoteOn { project: key, track_id, pitch, velocity });
        }
        AudioCommand::PreviewNoteOff { track_id, pitch, .. } => {
            cmd_tx.send(EngineCommand::PreviewNoteOff { project: key, track_id, pitch });
        }
        AudioCommand::SetRecordingLanes { lanes, .. } => {
            // Phase 4 Step C-2: GUI が「現在 recording 中の lane」 セットを
            // 送ってきた。 集合は off-thread で作って便で送り、 audio thread
            // は次 buffer から `fill_track_param_ramps` で該当 lane の
            // curve eval を skip する (旧集合の解放も off-thread)。
            ctl.recording_lanes = Arc::new(lanes.into_iter().collect());
            ctl.republish(session_sample_rate, phase_tables);
        }
        AudioCommand::SetProjectDir { dir, .. } => {
            // `compile_audio_schedule` が `AudioSourcePath::ProjectRelative`
            // を `<project_dir>/samples/<...>` に解決するのに使う。
            // `None` for unsaved projects.
            // GUI は LoadSong のたびに送ってくる (編集中は毎フレーム) ので、変わったときだけ差し替えて記録する。
            let current = shared.project_dir.load_full(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
            if current.as_deref() != dir.as_ref() {
                shared.project_dir.store(dir.as_ref().map(|p| Arc::new(p.clone())));
                tracing::info!(project = key.0, ?dir, "project_dir updated");
            }
        }
        // r.md #129: SC Listen / device scope は「聴き方・見方の都合」で Song に載らない。
        // RT が buffer 頭で読んで `NativeIo` に組む (§8.7 / §11.2)。Listen を持たない種類の id は RT の op が
        // 一致しないので効かない。
        AudioCommand::SetScListen { device_id, .. } => {
            shared.sc_listen_device.store(device_id.unwrap_or(0), Ordering::Release);
        }
        // r.md #157: 再生中のコードの試聴も「聴き方」。計画は次の便で Song から組む。
        AudioCommand::SetChordAudition { track_id, voicing, .. } => {
            ctl.chord_audition.set(track_id, voicing);
            ctl.republish(session_sample_rate, phase_tables);
        }
        // r.md #151: Δ (差分試聴) も「聴き方」。上限を超えたぶんは捨て、余りの slot は空き (0) に戻す。
        AudioCommand::SetDeltaDevices { device_ids, .. } => {
            let mut ids = device_ids.iter().copied().filter(|&id| id != 0);
            for slot in &shared.delta_devices {
                slot.store(ids.next().unwrap_or(0), Ordering::Release);
            }
        }
        // r.md #161: フォローアクションの全体 on/off も「聴き方」。RT が buffer 頭で読む。
        AudioCommand::SetFollowActionsEnabled { enabled, .. } => {
            shared.follow_actions_enabled.store(enabled, Ordering::Release);
        }
        AudioCommand::SetDeviceScopes { device_ids, .. } => {
            ctl.device_scope_watch = device_scope_watch(&ctl.device_scope_watch, &device_ids);
            ctl.republish(session_sample_rate, phase_tables);
        }
        // MIDI Capture の試聴 (`docs/plan_global_sampler.md`)。
        cmd @ (AudioCommand::PreviewSequence { .. } | AudioCommand::PreviewSequenceStop { .. }) => {
            if sampler::handle_project_command(cmd, &shared, &mut ctl.preview_seq_generation) {
                ctl.republish(session_sample_rate, phase_tables);
            }
        }
        other => {
            // OpenProject / CloseProject / SetScopeProject / offline jobs / デバイス全体の
            // command はここへ来ない (`recv_loop` が先に振り分ける)。
            tracing::warn!(?other, project = key.0, "unexpected command in project handler");
        }
    }
}

/// `LoadSong`: 値域を正規化し、同じ slot で別ファイルが開かれたかを判定して、
/// audio clip schedule (reuse-only 部分) + topology bundle を publish する。
fn load_song(
    ctl: &mut ProjectCtl,
    song: &mut common::model::Song,
    session_sample_rate: u32,
    decode_tx: &std::sync::mpsc::Sender<DecodeJob>,
    phase_tables: &ModPhaseTableBuilder,
) {
    let shared = Arc::clone(&ctl.shared);
    // IPC は信頼境界なので、 受信した song の値域を store 前に
    // 正規化 (bpm/time_sig/length/loop/framerate を有限・正に)。
    // これで下流の divisor (samples_per_beat 等) が NaN / 0 /
    // 負値で壊れない。 idempotent。
    song.sanitize_ranges();
    // このタブに別のファイルが読み込まれたか (`Song::project_id` は v24 で
    // 導入されたプロジェクト同一性の SSoT。New で採番し save/load で
    // 保持される)。Song 内の id (track / device / audio_source /
    // ModSource …) はどれも project ごとに 1 から再採番されるので、
    // 変わった瞬間に **それらを key にした状態は全部無効** になる。
    let previous = shared.loaded_project_id.swap(song.project_id, Ordering::AcqRel);
    let project_switched = previous != song.project_id;
    // 初めての曲 (0) では捨てない: 先に届いている登録と遅れの報告は、この曲の物 (engine を起こし直したとき、plugin host の
    // 返事は曲より先に着きうる)。
    if project_switched && previous != 0 {
        tracing::info!(
            project = shared.key.0,
            project_id = song.project_id,
            "song identity switched in slot; dropping song-scoped engine state"
        );
        // 旧 song の device の shmem 参照。 破棄は daw_gui の
        // ClosePluginShmem に依存していたが、 その列挙元 (帳簿) に
        // 取りこぼしがあると前 song の instance を掴んだまま
        // 音を出してしまう。 device_id も song ごとに 1 から
        // 再採番されるので、 ここで一括して捨てる (新 song の
        // 分は SetSlotPlugin → SlotPluginLoaded → OpenPluginShmem
        // で必ず後から届く)。
        shared.plugin_refs.store(Arc::new(HashMap::new()));
        // track_id keyed。 非空のまま持ち越すと新 song の同番号
        // track の automation が bypass されたままになる (下の publish が新 song と同じ便で運ぶ)。
        ctl.recording_lanes = Arc::new(RecordingLanes::new());
        // device_id keyed の PDC 入力も同じく song スコープ。
        // 持ち越すと新 song の同番号 device が、 まだ何も報告して
        // いないのに前 song の latency で補償される。
        shared
            .device_latencies
            .store(Arc::new(crate::graph::DeviceLatencies::new()));
        shared.device_tails.store(Arc::default());
        // 試聴の残りのノートも track_id で行き先を持つ。
        shared.preview_sequence.store(None);
        // 録音中の素材も id で引く。
        shared.recording_sources.store(Arc::default());
    }
    let project_dir_g = shared.project_dir.load(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    let project_dir: Option<std::path::PathBuf> =
        project_dir_g.as_ref().map(|arc| (**arc).clone());
    // Bump the schedule version so any in-flight decode for an older
    // song is discarded when it tries to publish (r.md #7 B)。
    let generation = shared.schedule_generation.fetch_add(1, Ordering::AcqRel) + 1;
    let song = Arc::new(std::mem::take(song));
    // Phase 1: publish a reuse-only schedule synchronously. Sources
    // already decoded in the live renderer are Arc-cloned (no
    // decode), so BPM change / edit / scrub re-compile with zero
    // decode and never block the receive loop. Sources not yet
    // decoded are left out — their events stay silent until the
    // worker fills them in.
    let recordings = shared.recording_sources.load_full(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    let prev = shared.audio_clip_renderer.load(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    let prev_ref: &audio_clip_renderer::AudioClipRenderer = &prev;
    let partial = audio_clip_renderer::compile_audio_schedule(
        &song,
        Some(prev_ref),
        &recordings,
        project_dir.as_deref(),
        session_sample_rate,
        false,
    );
    // main 側: 未 decode 判定は id 一致でなく origin (解決済み絶対
    // パス) 一致で行う。 r.md #40 側: publish が stretch engine pool の
    // 配送も担うので session SR が要る。
    let needs_decode =
        audio_clip_renderer::has_undecoded_sources(&song, &partial, &recordings, project_dir.as_deref());
    drop(prev);
    publish_audio_clip_schedule(&shared, generation, partial, session_sample_rate);
    // 本物のセルになった録音は、いま組んだ描画がメモリを引き継いだので表から外してよい。
    if let Some(next) = recordings.settled(&song) {
        shared.recording_sources.store(Arc::new(next));
    }
    // topology publish: routing schedule + tempo map を off-thread
    // で compile して RT へ wait-free 配送 (shared.song もここで更新)。
    ctl.publish_bundle(
        Some(Arc::clone(&song)),
        session_sample_rate,
        Topology::Recompile {
            reset_song_scoped_state: project_switched,
        },
        phase_tables,
    );
    // Phase 2: hand off to the background worker for full decode of
    // any missing source. Skipped when everything was reusable
    // (= BPM change / edit / scrub → decode ゼロ で即完結)。
    if needs_decode {
        let _ = decode_tx.send(DecodeJob {
            project: shared,
            song,
            recordings,
            project_dir,
            generation,
        });
    }
}

/// `SetDeviceLatency`: PDC の入力更新 → 値が変わったときだけ再 compile。
fn set_device_latency(
    ctl: &mut ProjectCtl,
    device_id: u64,
    samples: u32,
    from_song: bool,
    session_sample_rate: u32,
    phase_tables: &ModPhaseTableBuilder,
) {
    let shared = Arc::clone(&ctl.shared);
    // 報告値はプラグイン (= 信頼できない外部コード) が返した u32 で、
    // そのまま遅延線の長さになる。 実在するプラグインの latency は
    // 高々数百 ms なので、 10 秒相当で頭打ちにして異常値で確保を
    // 暴走させない (FFI / IPC 境界の値域検証)。
    let max_samples = session_sample_rate.saturating_mul(10);
    let samples = if samples > max_samples {
        tracing::warn!(
            device_id,
            samples,
            max_samples,
            "plugin reported an implausible latency; clamping"
        );
        max_samples
    } else {
        samples
    };
    // PDC の入力更新。 表は off-RT でしか読まれない (compile 時のみ)
    // ので、 copy-on-write で差し替えて schedule を組み直す。
    // 値が変わらないなら再 compile しない (plugin host は load ごとに
    // 0 でも必ず報告してくるので、 無条件 recompile は起動時に
    // device 数ぶんの無駄な再 compile を生む)。
    let current = shared.device_latencies.load(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    let mut next = (**current).clone();
    next.report(device_id, samples, from_song);
    if next == **current {
        return;
    }
    drop(current);
    tracing::info!(project = shared.key.0, device_id, samples, from_song, "device latency updated (PDC 再 compile)");
    shared.device_latencies.store(Arc::new(next));
    // song が届く前の報告もあり得る (plugin load の方が速い) —
    // その場合は表だけ更新し、 次の LoadSong の compile が拾う。
    let song = shared.song.load_full(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    if song.is_some() {
        ctl.publish_bundle(
            song,
            session_sample_rate,
            // 同 project の再 compile。 DelayLine / FollowerSlot の
            // 走行状態は引き継ぐ (曲は変わっていない)。
            Topology::Recompile {
                reset_song_scoped_state: false,
            },
            phase_tables,
        );
    }
}

/// `SetLoadingDevices` (r.md #131): 読み込み中の device の表を差し替え、**実行するトラックが変わるときだけ**
/// schedule を組み直す。1 つのトラックに plugin が複数あれば最後の 1 つの読み込みが済むまで実行は変わらないので、
/// 曲を開いた直後の load 応答のたびに再 compile しない (`set_device_latency` の「値が変わらないなら組み直さない」と同じ)。
fn set_loading_devices(
    ctl: &mut ProjectCtl,
    next: crate::graph::LoadingDevices,
    session_sample_rate: u32,
    phase_tables: &ModPhaseTableBuilder,
) {
    let shared = Arc::clone(&ctl.shared);
    let current = shared.loading_devices.load_full(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    if *current == next {
        return;
    }
    let next = Arc::new(next);
    shared.loading_devices.store(Arc::clone(&next));
    // song が届く前の宣言もある (曲を開くとき GUI は `LoadSong` の前に送る) — その場合は表だけ更新し、LoadSong の compile が拾う。
    let song = shared.song.load_full(); // arch-lint: allow-arcswap-load (off-RT: recv loop)
    let Some(s) = song.as_deref() else { return };
    let mix = common::protocol::RenderScope::Mix;
    if crate::graph::executable_tracks(s, &current, mix) == crate::graph::executable_tracks(s, &next, mix) {
        return;
    }
    tracing::info!(project = shared.key.0, loading = next.len(), "loading devices changed (実行するトラックの再 compile)");
    ctl.publish_bundle(
        song,
        session_sample_rate,
        // 同じ曲の再 compile。走行状態 (DelayLine / FollowerSlot) は引き継ぐ。
        Topology::Recompile { reset_song_scoped_state: false },
        phase_tables,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::protocol::PreviewNote;

    fn empty_bundle() -> RtBundle {
        RtBundle {
            song: None,
            song_index: Arc::default(),
            song_bounds: SongBounds::default(),
            tempo_map: Arc::new(common::tempo_map::TempoMap::from_song(&common::model::Song::default())),
            schedule: None,
            reset_song_scoped_state: false,
            scratch_growth: None,
            launcher_growth: None,
            plane: None,
            follower_maps: None,
            plugin_refs: Arc::new(std::collections::HashMap::new()),
            preview_sequence: None,
            loop_region: common::model::LoopRegion::default(),
            recording_lanes: Arc::new(RecordingLanes::new()),
            chord_audition: Arc::default(),
            audio_clip_renderer: Arc::new(audio_clip_renderer::AudioClipRenderer::empty()),
            device_scope_watch: [0; MAX_DEVICE_SCOPES],
            mod_plan: None,
            mod_phase_table: None,
            input_stage: None,
            audio_take: None,
        }
    }

    /// device scope の slot は device ごとに据え置く: 外れた device の slot だけ空き、残った device は動かず、
    /// 新しい device は空いた slot に入る (詰め直すと、見え続けている EQ の slot が動いてスペクトラムが途切れる)。
    #[test]
    fn device_scope_slots_stay_put_for_devices_that_remain() {
        let empty = [0u64; MAX_DEVICE_SCOPES];
        let a = device_scope_watch(&empty, &[0, 7, 7, 9, 11]);
        assert_eq!(&a[..4], &[7, 9, 11, 0], "0 と重複を除いて空きから詰める");
        // 上の 7 が外れ、下に 13 が入った (スクロール): 9 / 11 は同じ slot のまま、13 は 7 の空きへ。
        let b = device_scope_watch(&a, &[9, 11, 13]);
        assert_eq!(&b[..4], &[13, 9, 11, 0]);
        assert_eq!(device_scope_watch(&b, &[]), empty, "何も要らなければ全部空く");
        // 上限を超えたぶんは捨てる。
        let many: Vec<u64> = (1..=MAX_DEVICE_SCOPES as u64 + 3).collect();
        let full = device_scope_watch(&empty, &many);
        assert!(full.iter().all(|&id| id != 0) && !full.contains(&(MAX_DEVICE_SCOPES as u64 + 1)));
    }

    /// 不変条件 4: RT は共有面の `ArcSwap` を load しない。ループ / 録音中の lane / device scope の対象と、
    /// decode worker が差し替えた audio clip renderer は便で届き、RT が置き換えた旧値は RT で解放されず
    /// recycle ring で off-thread に戻る。
    #[test]
    fn rt_が読む聴き方と_renderer_は便で届き旧値は_off_thread_で捨てる() {
        use common::model::{AutomationTarget, LoopRegion};
        let engine = EngineShared::new();
        let bridge = AudioBridgeHandle::create(&format!("daw01_test_ctl_view_{}", std::process::id())).unwrap();
        let (mut project_tx, mut project_rx) = rtrb::RingBuffer::new(4);
        let mut projects = HashMap::new();
        assert!(open_project(ProjectKey(1), &mut projects, &engine, &bridge, &mut project_tx));
        let Ok(ProjectDelivery::Open(mut rt)) = project_rx.pop() else { panic!("Open 便") };
        let ctl = projects.get_mut(&ProjectKey(1)).expect("ctl");
        let phase_tables = ModPhaseTableBuilder::spawn();
        let (mut cmd_tx, _cmd_rx) = EngineCommandSender::channel();
        let (decode_tx, _decode_rx) = std::sync::mpsc::channel();
        let sr = 48_000;

        // 開いた直後は何も送り直さない (RT は最初からミラーと同じ renderer を持つ)。
        ctl.housekeeping(sr, &phase_tables, None);
        assert_eq!(rt.bundle_rx.slots(), 0, "送り直していない");
        assert!(Arc::ptr_eq(&rt.audio_clip_renderer, &ctl.shared.audio_clip_renderer.load_full())); // arch-lint: allow-arcswap-load (test)

        let project = ProjectKey(1);
        let region = LoopRegion { enabled: true, start_beat: 4.0, end_beat: 8.0 };
        for cmd in [
            AudioCommand::SetLoop { project, region },
            AudioCommand::SetRecordingLanes { project, lanes: vec![(3, AutomationTarget::SongTempo)] },
            AudioCommand::SetDeviceScopes { project, device_ids: vec![0, 7, 7, 9] },
        ] {
            handle_project_command(ctl, cmd, sr, &mut cmd_tx, &decode_tx, &phase_tables);
        }
        let old_lanes = Arc::clone(&rt.recording_lanes);
        rt.refresh_bundle();
        assert_eq!(rt.loop_region, region);
        assert!(rt.recording_lanes.contains(&(3, AutomationTarget::SongTempo)));
        assert_eq!(&rt.device_scope_watch[..3], &[7, 9, 0], "0 と重複を除いて詰める");
        assert_eq!(Arc::strong_count(&old_lanes), 2, "旧集合は RT ではなく recycle ring が持っている");

        // decode worker の publish (ミラーの差し替え) は housekeeping が RT へ送り直す。
        let old_renderer = Arc::clone(&rt.audio_clip_renderer);
        publish_audio_clip_schedule(&ctl.shared, 1, audio_clip_renderer::AudioClipRenderer::empty(), sr);
        ctl.housekeeping(sr, &phase_tables, None);
        rt.refresh_bundle();
        assert!(Arc::ptr_eq(&rt.audio_clip_renderer, &ctl.shared.audio_clip_renderer.load_full())); // arch-lint: allow-arcswap-load (test)
        assert!(!Arc::ptr_eq(&rt.audio_clip_renderer, &old_renderer));
        assert_eq!(Arc::strong_count(&old_renderer), 2, "旧 renderer は RT ではなく recycle ring が持っている");
        ctl.housekeeping(sr, &phase_tables, None);
        assert_eq!(Arc::strong_count(&old_renderer), 1, "housekeeping (off-thread) が捨てる");
    }

    /// 曲より先に届いた遅れの報告は、初めての曲には使う。別の曲に替わったら、試聴の残りと
    /// 一緒に捨てる。
    #[test]
    fn 曲より先に届いた報告は初めての曲に使い_別の曲では試聴ごと捨てる() {
        let engine = EngineShared::new();
        let bridge = AudioBridgeHandle::create(&format!("daw01_test_ctl_early_{}", std::process::id())).unwrap();
        let (mut project_tx, _project_rx) = rtrb::RingBuffer::new(4);
        let mut projects = HashMap::new();
        let project = ProjectKey(1);
        assert!(open_project(project, &mut projects, &engine, &bridge, &mut project_tx));
        let ctl = projects.get_mut(&project).expect("ctl");
        let phase_tables = ModPhaseTableBuilder::spawn();
        let (mut cmd_tx, _cmd_rx) = EngineCommandSender::channel();
        let (decode_tx, _decode_rx) = std::sync::mpsc::channel();
        let early = AudioCommand::SetDeviceLatency { project, device_id: 5, samples: 64, from_song: false };
        let songs = [7, 7, 8].map(|project_id| AudioCommand::LoadSong { project, song: common::model::Song { project_id, ..Default::default() } });
        let mut kept = Vec::new();
        for cmd in std::iter::once(early).chain(songs) {
            handle_project_command(ctl, cmd, 48_000, &mut cmd_tx, &decode_tx, &phase_tables);
            kept.push(**ctl.shared.device_latencies.load() != crate::graph::DeviceLatencies::new()); // arch-lint: allow-arcswap-load (test)
        }
        assert_eq!(kept, [true, true, true, false]);

        let preview = AudioCommand::PreviewSequence {
            project,
            track_id: 1,
            notes: vec![PreviewNote { offset_frames: 0, duration_frames: 48_000, pitch: 60, velocity: 100 }],
        };
        let songs = [8, 9].map(|project_id| AudioCommand::LoadSong { project, song: common::model::Song { project_id, ..Default::default() } });
        let mut playing = Vec::new();
        for cmd in std::iter::once(preview).chain(songs) {
            handle_project_command(ctl, cmd, 48_000, &mut cmd_tx, &decode_tx, &phase_tables);
            playing.push(ctl.shared.preview_sequence.load().is_some()); // arch-lint: allow-arcswap-load (test)
        }
        assert_eq!(playing, [true, true, false], "試聴は編集では続き、別の曲では止まる");
    }

    /// transport 要求とランチャー操作は command ring で audio thread へ渡る。括りの中身は閉じたときの 1 件に
    /// まとまり、括りの外は届いた順に 1 件ずつ出る (共有面の atomic を受信スレッドから直接書かない)。
    #[test]
    fn transport_とランチャー操作は_ring_で渡り括りは_1_件になる() {
        let engine = EngineShared::new();
        let bridge = AudioBridgeHandle::create(&format!("daw01_test_ctl_atomic_{}", std::process::id())).unwrap();
        let (mut project_tx, _project_rx) = rtrb::RingBuffer::new(4);
        let mut projects = HashMap::new();
        let project = ProjectKey(1);
        assert!(open_project(project, &mut projects, &engine, &bridge, &mut project_tx));
        let ctl = projects.get_mut(&project).expect("ctl");
        let phase_tables = ModPhaseTableBuilder::spawn();
        let (mut cmd_tx, mut cmd_rx) = EngineCommandSender::channel();
        let (decode_tx, _decode_rx) = std::sync::mpsc::channel();
        let mut send = |ctl: &mut ProjectCtl, cmd| {
            handle_project_command(ctl, cmd, 48_000, &mut cmd_tx, &decode_tx, &phase_tables);
        };

        send(ctl, AudioCommand::BeginAtomic { project });
        send(ctl, AudioCommand::SeekTo { project, samples: 4_800 });
        send(ctl, AudioCommand::Play { project, preroll_samples: 0 });
        send(ctl, AudioCommand::LaunchCellFrom { project, track_id: 1, lane_id: 0, clip_id: 9, phase_beats: 1.5 });
        send(ctl, AudioCommand::RephaseLauncherRows { project, phase_beats: 1.5 });
        assert!(cmd_rx.pop().is_err(), "括りが閉じる前に出た");
        send(ctl, AudioCommand::EndAtomic { project });
        send(ctl, AudioCommand::Stop { project });

        let mut got = Vec::new();
        while let Ok(EngineCommand::Atomic { batch, .. }) = cmd_rx.pop() {
            got.push(batch);
        }
        assert_eq!(got.len(), 2, "括りで 1 件 + 括りの外の Stop で 1 件: {got:?}");
        assert_eq!(got[0].launches().count(), 2);
        // 受信スレッドは共有面へ書いていない (置くのは audio thread の `pump_commands`)。
        assert_eq!(ctl.shared.pending_seek.load(Ordering::Acquire), engine::NO_PENDING_SEEK);
        assert_eq!(ctl.shared.playback.load(Ordering::Acquire), engine::PlaybackCommand::Stop as u8);
        got[0].store_transport(&ctl.shared);
        assert_eq!(ctl.shared.pending_seek.load(Ordering::Acquire), 4_800);
        assert_eq!(ctl.shared.playback.load(Ordering::Acquire), engine::PlaybackCommand::Play as u8);
    }

    /// 配線の壊れた曲 (居ない親・送りの循環) が届いた間は無音になるだけで、直った便で、鳴っていたノートを離せる。
    #[test]
    fn 組めない配線を挟んでも鳴っていたノートを離せる() {
        use crate::graph::program::TrackRole;
        use common::model::{Device, PluginInstance, Send, Song, Track};
        let engine = EngineShared::new();
        let bridge = AudioBridgeHandle::create(&format!("daw01_test_ctl_broken_{}", std::process::id())).unwrap();
        let (mut project_tx, mut project_rx) = rtrb::RingBuffer::new(4);
        let mut projects = HashMap::new();
        let project = ProjectKey(1);
        assert!(open_project(project, &mut projects, &engine, &bridge, &mut project_tx));
        let Ok(ProjectDelivery::Open(mut rt)) = project_rx.pop() else { panic!("Open 便") };
        let ctl = projects.get_mut(&project).expect("ctl");
        let phase_tables = ModPhaseTableBuilder::spawn();
        let (mut cmd_tx, _cmd_rx) = EngineCommandSender::channel();
        let (decode_tx, _decode_rx) = std::sync::mpsc::channel();
        let ports = common::port_config::PortConfig { has_note_input: true, has_audio_output: true, ..Default::default() };
        let synth = PluginInstance { id: 21, ..PluginInstance::with_ports("test.synth".into(), common::plugin_format::PluginFormat::Clap, ports) };
        let good = Song {
            project_id: 7,
            tracks: vec![Track { id: 1, devices: vec![Device::Plugin(synth)], ..Track::default() }, Track { id: 2, ..Track::default() }],
            ..Song::default()
        };
        let mut orphan = good.clone();
        orphan.tracks[1].parent_group_id = Some(99);
        let mut looped = good.clone();
        for (from, to) in [(0, 2), (1, 1)] {
            looped.tracks[from].sends.push(Send { id: 1, dest_track_id: to, gain: 1.0, mode: Default::default(), enabled: true });
        }
        let mut load = |ctl: &mut ProjectCtl, rt: &mut ProjectRt, song: &Song| {
            handle_project_command(ctl, AudioCommand::LoadSong { project, song: song.clone() }, 48_000, &mut cmd_tx, &decode_tx, &phase_tables);
            rt.refresh_bundle();
        };
        for broken in [orphan, looped] {
            load(ctl, &mut rt, &good);
            rt.cached_schedule.track_programs[0].note_inputs[0].voices.note_on(99, 62, 0, 0.0, 0.0, 1.0);
            load(ctl, &mut rt, &broken);
            assert!(rt.cached_schedule.track_programs.iter().all(|p| p.role == TrackRole::Disabled));
            assert_eq!(rt.cached_schedule.track_programs.len(), 2);
            load(ctl, &mut rt, &good);
            let mut left = Vec::new();
            rt.cached_schedule.track_programs[0].note_inputs[0].voices.hear(0, 1.0, |v| left.push(v.note_id));
            assert_eq!(left, [99]);
        }
    }

    /// r.md #131: 読み込み中の device の表 (`SetLoadingDevices`) は compile の入力。曲より先に届いた表も `LoadSong` の
    /// compile が拾い、読み込み中の plugin を持つトラックは RT の schedule で実行されない。実行するトラックが変わる
    /// ときだけ組み直した schedule を送る (plugin を 2 つ持つトラックは 2 つ目の読み込みが済むまで変わらない)。
    #[test]
    fn 読み込み中の_device_を持つトラックは_rt_で実行されず_確定した便で戻る() {
        use crate::graph::program::TrackRole;
        use common::model::{Device, PluginInstance, Song, Track};
        let engine = EngineShared::new();
        let bridge = AudioBridgeHandle::create(&format!("daw01_test_ctl_loading_{}", std::process::id())).unwrap();
        let (mut project_tx, mut project_rx) = rtrb::RingBuffer::new(4);
        let mut projects = HashMap::new();
        assert!(open_project(ProjectKey(1), &mut projects, &engine, &bridge, &mut project_tx));
        let Ok(ProjectDelivery::Open(mut rt)) = project_rx.pop() else { panic!("Open 便") };
        let ctl = projects.get_mut(&ProjectKey(1)).expect("ctl");
        let phase_tables = ModPhaseTableBuilder::spawn();
        let (mut cmd_tx, _cmd_rx) = EngineCommandSender::channel();
        let (decode_tx, _decode_rx) = std::sync::mpsc::channel();
        let sr = 48_000;
        let project = ProjectKey(1);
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
        let song = Song {
            project_id: 7,
            tracks: vec![Track { id: 1, devices: vec![fx(10), fx(11)], ..Track::default() }, Track { id: 2, ..Track::default() }],
            ..Song::default()
        };
        let mut send = |ctl: &mut ProjectCtl, cmd| handle_project_command(ctl, cmd, sr, &mut cmd_tx, &decode_tx, &phase_tables);
        let roles = |rt: &ProjectRt| rt.cached_schedule.track_programs.iter().map(|p| p.role).collect::<Vec<_>>();

        send(ctl, AudioCommand::SetLoadingDevices { project, device_ids: vec![10, 11] });
        assert_eq!(rt.bundle_rx.slots(), 0, "曲が無いうちは表を持つだけ");
        send(ctl, AudioCommand::LoadSong { project, song });
        rt.refresh_bundle();
        assert_eq!(roles(&rt), vec![TrackRole::Disabled, TrackRole::Leaf], "読み込み中の plugin を持つトラックは実行しない");

        send(ctl, AudioCommand::SetLoadingDevices { project, device_ids: vec![11] });
        assert_eq!(rt.bundle_rx.slots(), 0, "実行するトラックが変わらない差し替えでは組み直さない");
        send(ctl, AudioCommand::SetLoadingDevices { project, device_ids: Vec::new() });
        rt.refresh_bundle();
        assert_eq!(roles(&rt), vec![TrackRole::Leaf, TrackRole::Leaf], "読み込みが確定した便で実行に戻る");
    }

    /// BundlePublisher の drop-oldest: ring が full のとき新しい bundle が
    /// park され (最新優先、 superseded parked は off-thread drop)、 space が
    /// できたら flush で届く。
    #[test]
    fn bundle_publisher_parks_newest_on_full_ring() {
        let (tx, mut rx) = rtrb::RingBuffer::<RtBundle>::new(1);
        let mut publisher = BundlePublisher::new(tx, &format!("daw01_test_parks_{}", std::process::id()));
        publisher.send(empty_bundle()); // fills the 1-slot ring
        publisher.send(empty_bundle()); // full → parked
        publisher.send(empty_bundle()); // full → parked (previous parked dropped here)
        assert!(publisher.parked.is_some());
        // consumer drains one slot → flush delivers the parked newest.
        assert!(rx.pop().is_ok());
        publisher.flush();
        assert!(publisher.parked.is_none());
        assert!(rx.pop().is_ok());
    }

    /// `docs/plan_project_tabs.md` §3.3: open / close は telemetry slot と off-RT
    /// ミラーを対で更新し、RT へ Open / Close 便を送る。満杯なら open は失敗する。
    #[test]
    fn open_close_project_は_slot_とミラーを対で更新する() {
        let engine = EngineShared::new();
        let bridge = AudioBridgeHandle::create(&format!(
            "daw01_test_ctl_{}",
            std::process::id()
        ))
        .unwrap();
        let (mut project_tx, mut project_rx) = rtrb::RingBuffer::new(4);
        let mut projects = HashMap::new();
        assert!(open_project(ProjectKey(1), &mut projects, &engine, &bridge, &mut project_tx));
        assert!(open_project(ProjectKey(1), &mut projects, &engine, &bridge, &mut project_tx), "冪等");
        assert_eq!(projects.len(), 1);
        assert!(engine.project(ProjectKey(1)).is_some());
        assert!(bridge.find_project(ProjectKey(1)).is_some());
        assert!(matches!(project_rx.pop(), Ok(ProjectDelivery::Open(_))));

        close_project(ProjectKey(1), &mut projects, &engine, &mut project_tx);
        assert!(projects.is_empty());
        assert!(engine.project(ProjectKey(1)).is_none());
        assert!(matches!(project_rx.pop(), Ok(ProjectDelivery::Close(ProjectKey(1)))));
        // slot は RT が返すまで生きている (reap で解放)。
        assert!(bridge.find_project(ProjectKey(1)).is_some());
    }

    /// `docs/plan_project_tabs.md` §3.3: telemetry slot は **RT が `ProjectRt` を
    /// 返してから**解放する。close の時点で空けると、RT がまだ書いている面を次の
    /// タブが claim して、閉じたタブの playhead / メーターが新しいタブに出る。
    #[test]
    fn reap_は_rt_が返してから_telemetry_slot_を解放する() {
        let bridge = AudioBridgeHandle::create(&format!(
            "daw01_test_reap_{}",
            std::process::id()
        ))
        .unwrap();
        let slot = bridge.claim_project_slot(ProjectKey(1)).unwrap();
        let (shared, pool_rx, pool_recycle_tx) =
            ProjectShared::new_with_stretch_rings(ProjectKey(1), slot);
        let (_bundle_tx, bundle_rx) = rtrb::RingBuffer::new(1);
        let (recycle_tx, _recycle_rx) = rtrb::RingBuffer::new(1);
        let rt = ProjectRt::new(
            common::process_data::MAX_FRAMES,
            Arc::new(shared),
            bundle_rx,
            recycle_tx,
            pool_rx,
            pool_recycle_tx,
        );
        let (mut returned_tx, mut returned_rx) = rtrb::RingBuffer::<Box<ProjectRt>>::new(2);

        // RT がまだ返していない間は解放しない。
        reap_closed_projects(&mut returned_rx, &bridge);
        assert!(bridge.find_project(ProjectKey(1)).is_some(), "返る前は slot が生きている");

        // 返ってきたら解放し、同じ slot を次のタブが使える。
        returned_tx.push(Box::new(rt)).ok().unwrap();
        reap_closed_projects(&mut returned_rx, &bridge);
        assert!(bridge.find_project(ProjectKey(1)).is_none(), "返ったら解放される");
        assert_eq!(bridge.claim_project_slot(ProjectKey(2)), Some(slot), "空いた slot を再利用");
    }
}
