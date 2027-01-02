//! `docs/plan_project_tabs.md` §5.1: **プロジェクト (= タブ) ごと**の状態。
//!
//! `AppData` は「いま見えているタブ」を [`ProjectState`] として `cur` に持ち、他のタブは
//! [`crate::state::Tabs`] に parked する。ここにあるのは **Song 由来の名前 (track / device /
//! clip id) で引くもの・タブごとに独立であるべきもの**だけ。アプリ全体で 1 つのもの
//! (IPC の tx / plugin DB / テーマ / app_config / 最近使ったファイル / モーダル) は
//! `AppData` 直下の group (`IpcState` / `UiPrefs` / `UiEphemeral` ...) に残す。
//!
//! 旧 `IpcState` / `VoicevoxState` / `UiPrefs` / `UiEphemeral` から機械的に切り出したので、
//! field の doc はそのまま。

use std::path::PathBuf;

use common::model::{AutomationClipKey, Song};
use common::protocol::ProjectKey;

use crate::app::{
    ArrLabelCache, ArrangeViewSnapshot,
    ArrangeZoomAnchor, ClipKey, ColorPickerTarget, DEFAULT_NOTE_DURATION,
    LoadedDeviceInfo, PendingStateRequest, PendingVocalSynthBounce,
    PluginParamsPanelCache, SendPickerState, TempoMapCache,
    TouchedParam, VocalSynthStatus, track_with,
};
use crate::audio_source_cache::AudioSourceCache;
use crate::handler::glue::PendingGlueBake;
use crate::state::{
    DeviceParamKey, LauncherUiState, LoudnessState, MediaState, ModRackHover, PluginParamTable, RecordingState,
    ScrubGesture, SelectionState, SongDoc, TransportState,
};

/// 応答待ちの plugin 読み込み 1 件 ([`ProjectIpc::pending_plugin_loads`] の値)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingLoad {
    /// v29: 要求 generation。応答はこれと一致するものだけ受理する。
    pub generation: u64,
    /// 音が出なくなった plugin ([`super::load_report::PluginProblem::is_lost`]) の載せ直しか。失敗しても、音は戻っていない。
    pub lost: bool,
    /// r.md #131: 確定するまでこの device のトラックを engine のグラフから外すか (`SetLoadingDevices` に載せるか)。
    ///
    /// 外すのは **そこに残す音が無い** とき — トラックが engine でまだ鳴っておらず (開いた / 有効に戻した / 貼り付けた /
    /// 読み込み中で外れている) 下の子も鳴っていないか、鳴っていた device を載せ直す (子プロセスの復旧) とき。外さないと、
    /// 登録の無い device を engine が素通しにした FX の掛かっていない音が鳴る。鳴っているトラック (か、鳴っている子の上に
    /// 戻った group) へ新しく置いた device (追加 / 移動 / undo で戻った) と、失敗して素通しになっていた device の再読込は
    /// 外さない — 置く前の音のまま鳴り続け、確定した瞬間から効く (外すとそのトラックと group の子が黙り、sidechain の
    /// キーが消え、PDC が外れる / 戻るたびに全体が飛ぶ)。
    ///
    /// `None` = まだ決めていない。追加の経路は Song に置く前に読み込みを頼むので、頼んだ時点では置き場所が分からない —
    /// この device を載せた構造を engine へ送る直前に `AppData::sync_loading_devices` が決める。応答待ちのまま別の
    /// トラックへ移したら決め直す (`None` に戻す)。
    pub holds_track: Option<bool>,
    /// 頼んだ音の番号 ([`crate::app_types::LoadedDeviceInfo::sound`])。
    pub sound: u64,
}

/// engine へ最後に送った構造で実行系に居たトラック 1 本 ([`ProjectIpc::sent_live_tracks`] の値)。
#[derive(Debug, Clone, Default)]
pub struct SentTrack {
    /// 載っていた plugin (Parallel の中も)。
    pub devices: std::collections::HashSet<u64>,
    /// 送った構造での親 group。
    pub parent: Option<u32>,
}

impl PendingLoad {
    /// 置き場所を見てから決める要求 ([`Self::holds_track`] = `None`)。
    #[must_use]
    pub fn undecided(generation: u64) -> Self {
        Self { generation, lost: false, holds_track: None, sound: 0 }
    }
}

/// 開いているプラグインエディタ 1 つについて、plugin_host へ最後に送ったもの。表示名 (r.md #133 の並び順の番号)・
/// プロジェクト名・出し先が開いた後に変わったら、`AppData::sync_plugin_editors` が差分だけ送り直す。
#[derive(Debug, Clone, PartialEq)]
pub struct OpenEditor {
    pub title: String,
    pub route: common::protocol::EditorRoute,
    /// 操作する所が本体の中か (偽なら自分の窓)。開くときに決め、`AppData::set_editor_in_main` だけが変える。
    pub in_main: bool,
}

/// 旧 `IpcState` の per-project 部分: plugin_host / daw_audio との帳簿 (device_id は
/// **この project 内の名前**。wire へは `ProjectKey` と組で出る)。
pub struct ProjectIpc {
    /// (r.md #5 ARA2) Last ARA clip-spec set sent to the plugin host per
    /// device (v29: 安定 `device_id` keyed)。 `SetupAraDocument` is sent only
    /// when an ARA device's track audio clips actually change — rebuilding the
    /// ARA document deactivates/reactivates the plug-in, so it must not happen
    /// on every song sync. Devices that disappear (removed / no longer ARA)
    /// get `ClearAraDocument`.
    pub(crate) ara_doc_cache: std::collections::HashMap<u64, Vec<common::protocol::AraClipSpec>>,
    /// (v29 §2) 旧 `AraSourceSpec::Pcm` の置換: in-memory (`Generated`) audio
    /// source を ARA に見せるために app cache へ書き出した WAV の path。
    /// key = `AudioSourceId`。 Generated source は immutable (bounce は毎回
    /// 新 source id) なので session 内 1 回の materialize で足りる。
    pub(crate) ara_pcm_materialized:
        std::collections::HashMap<common::model::AudioSourceId, PathBuf>,
    /// Phase 4 Step C-3 (`docs/plan_automation.md` §6): plugin GUI で knob 値が
    /// 変更されるたびに `PluginParamValueChangedFromChild` で受け取る最新値の
    /// cache。 `(device_id, param_id) -> plain value`。 audio bridge tick
    /// で `current_plain_value(PluginParam)` がここから plain 値を引いて
    /// `AutomationPoint` を生成する。 session-only / Undo 対象外。 device が
    /// 消える経路 (unload / 削除 / project 切替) で当該 entry を落とす。
    pub plugin_param_values: std::collections::HashMap<DeviceParamKey, f64>,
    /// 窓の操作で本物の gesture (CLAP `GESTURE_BEGIN` / VST3 `beginEdit`) を出したことのある device。
    /// これらには gesture を補わない (`AppData::infer_plugin_window_gesture`)。session-only。
    pub plugins_with_gestures: std::collections::HashSet<u64>,
    /// 補って開いている gesture。主ボタンを離すと `on_tick` が閉じる。
    pub inferred_plugin_gestures: std::collections::HashSet<DeviceParamKey>,
    /// Phase 2 (`docs/plan_automation.md` §7.5): plugin parameter
    /// 一覧キャッシュ。 plugin host が `PluginParamList` IPC で送って
    /// くるたびに上書き。 安定 `device_id` で identify、 Parameter
    /// Picker (Phase 3+) / lane の label 解決 / norm↔plain 変換に
    /// 使う。 session-only (save 対象外、 plugin reload で再取得)。
    /// 変わるたびに世代が進む (レーン名の世代キャッシュが読む、[`PluginParamTable`])。
    pub plugin_params: PluginParamTable,
    /// r.md #138: plugin host が `PluginKeyNames` で送ってくる鍵盤ごとの名前 (`device_id` →)。
    /// ピアノロールの鍵盤に描く。名前を申告しない plugin は entry 無し。session-only
    /// (plugin からの派生情報なので Song には保存せず dirty も立てない。reload で再取得)。
    pub plugin_key_names:
        std::collections::HashMap<u64, std::sync::Arc<crate::widgets::piano_roll::KeyNames>>,
    /// r.md #138: ピアノロールがいま鍵盤の名前を引いている device (閉じている / 音源無しは `None`)。
    /// 替わったときに plugin host へ取り直しを頼む (`AppData::refresh_key_names_on_show`)。
    pub key_names_shown_device: Option<u64>,
    /// `device_id` → 現在 plugin_host に load されている plugin の情報。
    /// Undo/Redo の reconcile (`reconcile_plugins_with_song`) で「Song の各
    /// device の plugin が host 側と一致しているか」 を device 粒度で diff する
    /// ために使う。 track を消す前に **Song から** device を列挙して
    /// `ClosePluginShmem` を撃つので (`plan_track_removal_ipc`)、 track → device
    /// の帳簿は持たない (r.md #71 プラグインのコピー / 移動: device の帰属は
    /// Song が SSoT、 複製すると移動で stale になる)。
    ///
    /// 更新タイミング: `SlotPluginLoaded` 受信時に insert、
    /// `SlotPluginUnloaded` 受信時と削除系編集の `_inner` 関数内で remove。
    pub loaded_devices: std::collections::HashMap<u64, LoadedDeviceInfo>,
    /// Phase 2 PR-C: plugin-FX bounce が進行中なら `Some`。 `None` で
    /// 新規 bounce を受け付ける。 同時 1 件のみ。 `AudioCommand::
    /// BounceClipFxOnline` 発火時に `Some` 化、 `AudioEvent::
    /// BounceClipFxComplete` 受信で `None` に戻す + 新 track / 新 clip
    /// 配置。 path / source_track / source_clip は IPC echo back と
    /// pending entry を identifier 照合するために保持。
    pub pending_clip_fx_bounce: Option<crate::handler::bounce_batch::PendingClipFxBounce>,
    /// Bounce 1 回ぶん (選んだクリップ全部) の残りと、焼き終えて置くのを待っているもの。
    pub bounce_batch: Option<crate::handler::bounce_batch::BounceBatch>,
    /// `J` (Glue) の焼き込みが進行中なら `Some` (`docs/plan_glue_bake.md`)。
    /// clip bounce と同じ offline render を共有するので**同時には走らせない**
    /// (どちらかが `Some` の間は新規を受け付けない)。トラックを 1 本ずつ焼き、
    /// 最後の `BounceClipFxComplete` で song へ適用してから `None` に戻す。
    pub pending_glue_bake: Option<PendingGlueBake>,
    /// 歌唱クリップ bounce の合成待ち。`PrepareVocalSynth` を送って
    /// `VocalSynthReady` を待つ間 stable id を退避し、 ready 受信で現在位置へ
    /// 解決して `start_clip_bounce` を呼ぶ。歌唱以外の bounce では使わない。
    pub pending_vocal_synth_bounce: Option<PendingVocalSynthBounce>,
    /// r.md #75: 曲全体の書き出し / ラウドネス解析の前の合成完了待ち。`PrepareVocalSynth` を送った device の
    /// 集合で、`VocalSynthReady` で 1 つずつ減らす。空になったら `ReinitAllPlugins` へ
    /// 進む。bounce (1 件) と違い **曲中の全 VOICEVOX device** が対象。
    ///
    /// 逐次 publish (フレーズ単位) にした以上、待たずに render すると **部分ミックス**を
    /// 掴む。plugin host 側で `done_gen` を守っても、待つ人がいなければ意味がない。
    pub pending_vocal_synth_export: std::collections::HashSet<u64>,
    /// いまの合成待ち (書き出し / 解析 / bounce のどれか 1 つ) の番号。待ちを始めるたびに進む。やめた待ちの返事も
    /// 後から必ず届くので、番号の違う返事は捨てる。
    pub vocal_synth_request: u64,
    /// いまの描画 (書き出し / 解析) が頼む初期化の番号。描画の準備を始めるたびに進む。やめた描画への返事も後から必ず届くので、
    /// 番号の違う返事は捨てる。
    pub reinit_request: u64,
    /// 焼き込みの番号と、描く前に初期化する plugin。engine が live を止めたと知らせるまで控えておく。
    pub bake_reinit: Option<(u64, Vec<u64>)>,
    /// which device (`PluginInstance::id`) plugin editors are currently open.
    /// The editor *windows* are created and owned by the plugin-host process;
    /// daw_gui only tracks open/closed state here for toggle / dedup / cleanup.
    pub open_plugin_guis: std::collections::HashMap<u64, OpenEditor>,
    /// v29: `SetSlotPlugin` を送ったが `SlotPluginLoaded` / `SlotPluginLoadFailed` がまだの device。
    /// While non-empty, Play is queued so the audio engine doesn't
    /// dispatch silent buffers for tracks whose plugins are still being
    /// loaded. 応答は entry の generation と一致するものだけ受理する
    /// (A→B 連続差し替えの stale 応答 race 対策、
    /// `docs/plan_arch_refactor.md` §7 世代 guard)。
    pub pending_plugin_loads: std::collections::HashMap<u64, PendingLoad>,
    /// r.md #131: engine へ最後に送った「読み込み中の device」(`AudioCommand::SetLoadingDevices`)。所有者は
    /// `pending_plugin_loads` (トラックを止める分) で、これは送信の差分を取るための写し (`AppData::sync_loading_devices`)。
    /// engine はこれを持つトラックをグラフに入れない。audio の respawn で新しいプロセスは空から始まるので捨てる。
    pub last_sent_loading_devices: std::collections::BTreeSet<u64>,
    /// r.md #131: engine へ最後に送った構造 (`LoadSong`) で実行系に居たトラック (master を含む)。読み込みがトラックを
    /// 止めるか ([`PendingLoad::holds_track`]) を決めるためだけの写し。曲を差し替えるとき (`teardown_all_loaded_plugins`)
    /// に捨てる (device / track の id は曲ごとの空間)。
    pub sent_live_tracks: std::collections::HashMap<u32, SentTrack>,
    /// `device_id → 直近の load 失敗理由`。 `SlotPluginLoadFailed` を受けた
    /// device は plugin_host に instance が無い (= そのセッション中ずっと
    /// 無音) 状態で song には残る。 ここに残すことでインスペクタが
    /// 「未ロード」として可視化し、 ユーザーが明示的に再 load できる
    /// (`DeviceEvent::ReloadDevice`)。 自動リトライはしない — plugin 側の
    /// 恒常的な失敗で無限ループになるため。
    ///
    /// entry の寿命: `track_pending_load` (= 新しい load 要求を送る唯一の
    /// 口) で消え、 `on_plugin_load_failed_from_child` と `on_plugin_silenced` で入る。 device が
    /// 消える経路 (`SlotPluginUnloaded` / device 削除 / project 切替) でも
    /// 落とす。 session-only (保存対象外)。
    ///
    /// r.md #165: 値は理由の種類 (この PC に無い / plugin の一覧が無い / host が読み込みに失敗した)。host に頼む前に
    /// 解決できなかったものも入る (`AppData::prepare_set_slot_plugin`)。開いたときの一覧は、確定した時点でこれから導く。
    pub failed_plugin_loads: std::collections::HashMap<u64, super::load_report::PluginProblem>,
    /// ユーザーが plugin picker で手動追加した plugin の集合 (値 = GUI 自動 open
    /// するか)。load 完了 (`on_plugin_loaded_from_child`) で consume し、値が true なら
    /// GUI 自動 open を `gui_open_requests` に queue する (新 plugin を signal path に入れる
    /// `LoadSong` は Song の編集 (epoch) が送る。この集合は関係しない)。
    /// `select_plugin_from_db` と device コピー (r.md #71) が `device_id` を積む。
    /// プロジェクト読込時の一斉復元では積まれない (= project-open 時の初回 LoadSong が
    /// 全 chain を渡すので per-plugin の再 sync は不要、 GUI も自動 open しない)。
    pub pending_added_plugin_finalize: std::collections::HashMap<u64, bool>,
    /// load 完了して「いま開く」段になった GUI auto-open 要求の queue。runner の
    /// frame loop が `drain_pending_gui_opens` で消費し `open_slot_gui` を呼ぶ。
    /// handle_event (IPC 受信) から直接 window を作らず frame loop へ 1 フレーム
    /// 遅延させる seam (headless test は frame loop を回さない → window を作らない)。
    pub(crate) gui_open_requests: Vec<u64>,
    /// `RequestAllStates` を発行した順に保持するキュー (**このタブの** round-trip)。
    /// front が現在 in-flight の request、後続は先行 request の応答後に順次 dispatch
    /// される。空の間は新規 request を発行するときに即時 `RequestAllStates` を送る。
    /// 詳細は [`PendingStateRequest`] / [`crate::app_types::DeferredEdit`]。
    /// `AllPluginStates { project }` は `AppData::handle_event` がこのタブへ配るので、
    /// タブごとに独立した queue でよい (in-flight は host 側も project ごと)。
    pub pending_state_queue: std::collections::VecDeque<PendingStateRequest>,
    /// いま in-flight な `RequestAllStates` (plugin-state round-trip) を送った時刻。
    /// 送信の瞬間に `Some(now)` を立て、応答が来たら `None` に戻す。plugin host が crash
    /// でなく **hang** した場合は応答が永久に来ないので、この時刻からの経過を見て諦める
    /// (`AppData::settings_unreachable`)。
    pub(crate) state_request_sent_at: Option<std::time::Instant>,
    /// いま応答を待っている `RequestAllStates` の番号 (`PluginCommand::RequestAllStates::request`)。
    /// `dispatch_front_state_request` が送るときに立て、その番号の応答か往復の破棄で `None` に戻す。
    /// **これと違う番号の応答は捨てる** — 待ちきれずに破棄した要求の応答が後から届いても、次の要求の
    /// 応答として受け取らない。
    pub(crate) awaited_state_request: Option<u64>,
    /// 待っている `RequestAllStates` の、途中まで届いた分 (`PluginEvent::PluginStatesSoFar`)。諦めるときに使う。
    pub(crate) states_so_far: Vec<common::protocol::SlotState>,
    /// 固まったプラグインの答えを待っている間の、名前と残りの秒数 (`handler::stuck_plugin`)。
    pub(crate) answer_wait: Option<crate::handler::stuck_plugin::AnswerWait>,
    /// 最後に振った要求の番号 (このタブの中で単調増加。タブの key は再利用しないので、タブごとで足りる)。
    pub(crate) last_state_request: u64,
    /// `pending_state_queue` の drain 待ちで保留しているガード操作 (`docs/plan_project_tabs.md`
    /// §5.1)。**このタブの round-trip に紐づくのでタブごとに持つ** — アプリ全体に 1 つだと、
    /// 別のタブの round-trip が drain した瞬間に「そのタブの dirty 状態」で再評価され、
    /// 未保存のタブが無確認で閉じられる。
    pub guard_pending_action: Option<crate::app_types::DirtyGuardAction>,
    /// r.md #160: いま in-flight な `RequestAllStates` を **送った瞬間** の `PluginEdits::last`。
    /// 応答の state が確実に含んでいるのはここまでの変更なので、保存 / 書き戻しが済みにするのもここまで。
    pub(crate) state_request_plugin_edits: u64,
    /// r.md #160: 閉じるときの比較の基準 (`handler::plugin_dirty`)。
    pub(crate) plugin_state_baseline: crate::handler::plugin_dirty::PluginStateBaseline,
    /// 走査し直した DB で `hybrid_instrument` を決め直す ([`AppData::resume_hybrid_marks`](crate::state::AppData))。
    pub(crate) hybrid_marks_due: bool,
    /// host へ最後に送った、つながっているサイドチェインの口 (`PluginInstance::wired_aux_inputs`)。device id → 口。
    pub(crate) sent_wired_inputs: std::collections::HashMap<u64, u8>,
    /// 曲へまだ写していない、plugin の口の報告 ([`AppData::resume_plugin_ports`](crate::state::AppData))。device id → 口。
    pub(crate) ports_due: std::collections::HashMap<u64, common::port_config::PluginPorts>,
    /// r.md #160: いまの閉じる / 終了の一連の確認の中で、このタブは比べて同じだった (または答えが出た)。
    /// 終了は全タブを頭から回り直すので、済んだタブをもう一度比べないための記録。
    pub(crate) unreported_check_passed: bool,
    /// いまの終了の確認の中での、このタブ (一度も保存していないプロジェクト) を保存を聞かずに次の起動へ
    /// 持ち越すかの扱い (`handler::hold_over`)。
    pub(crate) quit_hold: crate::handler::hold_over::QuitHold,
    /// 子プロセス sync (pull 型、 docs/plan_arch_refactor.md §7.5) の世代キー。
    /// [`AppData::flush_song_sync`] が最後に 6 段 choreography を実行したときの
    /// `SongDoc::sync_epoch()` (= 中身が変わった世代、再生状態の変更を含む)。
    /// runner の frame flush が `sync_epoch != last_synced_epoch` を見て 1 frame 1 回だけ LoadSong を送り、 scrub / MIDI-CC
    /// 等の連続編集を構造的に coalesce する (旧 `pending_host_sync` flag +
    /// `flush_pending_host_sync` 経路の置換)。 初期値 0 (SongDoc の epoch は 1 始まり
    /// なので初回 flush が必ず走る)。 session-only。
    pub last_synced_epoch: u64,
}

impl ProjectIpc {
    /// 送った `RequestAllStates` の応答を、もう待たない (届いた / 諦めた / こちらが捨てた)。
    pub(crate) fn forget_state_request(&mut self) {
        self.awaited_state_request = None;
        self.state_request_sent_at = None;
        self.states_so_far.clear();
    }

    /// 待ち行列があるのに、まだ頼んでいない (応答を受け取れない間に積まれた / 応答をこちらが捨てた)。
    pub(crate) fn holds_state_request(&self) -> bool {
        !self.pending_state_queue.is_empty() && self.awaited_state_request.is_none()
    }
}

/// 口パクの発注 1 つ ([`ProjectVoicevox::lipsync_inflight`]) を指す札。同じ入力で出し直しても、別の発注になる。
#[derive(Debug, Clone)]
pub struct LipsyncTicket(std::sync::Weak<u64>);

impl LipsyncTicket {
    #[must_use]
    pub fn of(order: &std::sync::Arc<u64>) -> Self {
        Self(std::sync::Arc::downgrade(order))
    }

    /// 結果をまだ待っているか。
    #[must_use]
    pub fn wanted(&self) -> bool {
        self.0.strong_count() > 0
    }
}

impl PartialEq for LipsyncTicket {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// 旧 `VoicevoxState` の per-project 部分 (口パク / 合成状態は track / device / clip id 付き)。
pub struct ProjectVoicevox {
    /// 口パク (lip-sync) の見直しの世代。曲を編集するたびに進み、`AppData::mark_lipsync_dirty` の timer は、値が
    /// 仕掛けたときのままなら (= それ以降変更なし) 発火する (続けた編集を 1 回にまとめる)。
    pub lipsync_gen: u64,
    /// 編集が落ち着くのを待っている (timer が仕掛かっている)。
    pub lipsync_settling: bool,
    /// 口を見直す用のある出力先 (口 track id)。`AppData::resume_lipsync` が、行けるようになったものから見に行く。
    pub lipsync_due: std::collections::BTreeSet<u32>,
    /// まだ聞けていない歌詞の読みがある。`AppData::resume_lyric_readings` が、聞けるようになったら聞く。
    pub(crate) lyric_readings_due: bool,
    /// 歌声トラックが歌う中身。増えたら、その本文の読みを聞く (`AppData::ask_readings_of_new_vocals`)。
    pub(crate) sung_contents: std::collections::HashSet<common::model::ContentId>,
    /// 結果を待っている口パクの背景生成: 出力先 → 発注した入力の fingerprint。待っていない発注の結果は捨てる (背景の
    /// thread は、ここから消えたことを `Weak` で見て、残りを聞かずに抜ける)。クリップ上のスピナーと全体の表示
    /// 「口パク生成中」も、これを見る (派生 UI 状態、非保存)。
    pub lipsync_inflight: std::collections::HashMap<u32, std::sync::Arc<u64>>,
    /// 出力先 → **いま曲にある口を作った入力** の fingerprint。いまの入力と違うものだけ作り直すので、track の名前・色・
    /// 音量など口に関わらない編集では何も起きない。記録が無い = 何から作った口か分からない = 作り直す (派生状態、非保存)。
    pub lipsync_fingerprints: std::collections::HashMap<u32, u64>,
    /// 声が無いうちに、別に聞いた音素で口を作った出力先。声ができたら作り直す (子音の長さが違うことがある)。
    pub lipsync_guessed: std::collections::BTreeSet<u32>,
    /// builtin VOICEVOX (歌唱/読み上げ) 合成の per-plugin 状態。key = 安定
    /// device id (v29)。
    /// `VoicevoxSynthStatus` IPC で更新。`busy` = 合成中、`failing_since = Some` は直近 HTTP が
    /// 失敗中 (= engine 未起動/起動途中)。一定時間 (= `VOICEVOX_ENGINE_WARNING`) 続いたら
    /// engine 未接続警告へ切り替える。plugin unload (`SlotPluginUnloadedFromChild`) で entry を消す。
    pub voicevox_synth_status: std::collections::HashMap<u64, VocalSynthStatus>,
    /// r.md #27: builtin VOICEVOX device ごとに、最後に `SetBuiltinPluginNoteMetadata`
    /// で送った `(bpm, chunk_secs, notes, talk)`。`sync_vocal_metadata` は epoch bump のたび
    /// (= あらゆる編集) に呼ばれるが、この device の歌唱/読み上げ入力が前回送信から
    /// 変わっていなければ **再送しない** (= builtin plugin が不要な再合成を走らせない。
    /// Transform 等の非 vocal 編集で VOICEVOX 合成が走る問題の修正)。差分検出で送信を
    /// 抑える `sync_ara_documents` の `ara_doc_cache` と同 idiom。device (re)load 時に
    /// 該当 entry を破棄して初回 seed 合成を保証する (`SlotPluginLoadedFromChild`)。
    pub voicevox_metadata_sent: std::collections::HashMap<u64, SungMetadata>,
    /// r.md #75: builtin VOICEVOX device ごとに、最後に `SetVocalSynthPriority` で送った
    /// 再生ヘッド位置 (拍)。1 拍以上動いたときだけ再送するための記憶 (= トランスポート中
    /// でも IPC は数 Hz 以下に収まる)。**再合成はトリガしない**軽量ヒントなので、
    /// `voicevox_metadata_sent` (再送デデュープ) とは別に持つ。
    pub priority_sent: std::collections::HashMap<u64, f64>,
}

/// builtin VOICEVOX device 1 つの歌唱 / 読み上げの入力 `(bpm, chunk_secs, notes, talk)`。
pub type SungMetadata = (f32, f32, Vec<common::plugin_metadata::NoteMetadata>, Vec<common::plugin_metadata::TalkMetadata>);

/// 旧 `UiPrefs` の per-project 部分 = `ViewState` として `.daw` に保存されるもの +
/// session-only だが Song スコープの id で引くもの。
#[derive(Debug)]
pub struct ProjectView {
    /// ショットが切り替える見方 ([`ScreenLook`](super::camera::ScreenLook))。
    pub look: super::camera::ScreenLook,
    /// ピアノロールで「ロック (参照専用)」にした **トラック** (track id)。lock された
    /// トラックの (表示中) note は淡色ゴーストで描画され、hit-test / 選択 / 編集から除外される。
    /// 凡例がトラック単位なのでロックもトラック単位 (そのトラックの表示クリップ全部に効く)。
    /// session 内 transient (非永続)。legend のロックトグルで増減。
    ///
    /// **これは「ユーザーの意思」 であって効力ではない** (r.md #64)。 実際に効くのは
    /// `AppData::is_pianoroll_clip_locked_in` = 「凡例に行が出ているトラック
    /// (`AppData::pianoroll_lock_rows_in`)」 ∧ 「この集合に居る」 の派生値。 凡例は 2 つ以上の
    /// トラックを出しているときだけ出るので、 1 トラックに絞ると **ロックは自動的に効かなくなり**、
    /// 戻すと元どおり効く。 こうしないと「ロック中トラックのクリップを 1 つだけ開くと
    /// ゴーストのまま編集できず、解除ボタンも画面に無い」 詰みが起きる。
    /// 効力を毎回導出することで『効いている ⟺ 解除ボタンが見えている』 が構造的に保たれる。
    pub locked_pr_tracks: std::collections::HashSet<u32>,
    /// FL Studio の smart length 互換: 直近に作成 / リサイズ / クリック選択した
    /// ノートの長さ (拍)。次の新規追加時のデフォルト長として使う。session 内
    /// in-memory のみ、永続化はしない。`DrawNote` / `PlaceNotes` /
    /// `SetNoteSelection` で更新。
    pub last_note_duration_beats: f64,
    /// piano_roll の Snap on/off (Snap toggle / `G` キー)。
    pub editor_snap_enabled: bool,
    /// `view::snap::SNAP_LABELS` の index。`view::snap::choice_to_mode` で SnapMode に変換。
    pub editor_snap_choice: u8,
    pub arrange_snap_enabled: bool,
    pub arrange_snap_choice: u8,
    /// Phase 7 B5 (`docs/plan_scale.html` §5.1): Snap on Draw toggle。 ON のとき
    /// piano_roll で note 追加時の pitch を `Song.scale_at(beat).snap(pitch)` で
    /// in-scale に寄せる。 piano_roll header の toggle で切替、 dirty は立てないが
    /// `ViewState` で保存する。 Highlight mode が前提 (Fold mode は
    /// widget 側で既に in-scale pitch を push する)。
    pub snap_on_draw: bool,
    /// r.md #65: プラグインエディタ窓の位置 / client サイズ (device_id → geometry)。
    /// 窓を所有するのは daw_plugin_host なので、値の一次情報は
    /// `PluginEvent::SlotGuiGeometry` (open 時 + rect が変わったとき + close 直前) だけ。
    /// ここは **その最新値のキャッシュ**で、`ViewState.plugin_editor_windows` として
    /// プロジェクトに保存され、次に開くときに `OpenSlotGuiEmbedded` へ載って復元される。
    /// 「見方の都合」なので更新しても dirty は立てない (memory `project_dirty_flag_rule`)。
    pub plugin_editor_windows:
        std::collections::HashMap<u64, common::model::EditorWindowGeometry>,
    /// 本体の中に出したプラグインエディタの見え方 (device_id ごと)。`ViewState.plugin_editor_panels` で保存する。
    pub plugin_editor_panels: std::collections::HashMap<u64, common::model::EditorPanelPlace>,
}

/// 予約した、ピアノロールの表示合わせ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFit {
    /// 予約したときに開いていたクリップ。
    pub shown: Vec<ClipKey>,
    /// 選んだ範囲に合わせる (`false` = クリップ全体)。
    pub to_range: bool,
}

/// 旧 `UiEphemeral` の per-project 部分 (hover / rename / スクラブ / テクスチャキャッシュ等、
/// Song スコープの id で引く一時状態)。
pub struct ProjectEphemeral {
    /// D3/D4: track/clip 名の `Arc<str>` キャッシュ ([`ArrLabelCache`])。 view から
    /// (`&self`) 更新するので `RefCell`。 AppData は GUI メインスレッド専有なので可。
    pub(crate) arr_label_cache: std::cell::RefCell<ArrLabelCache>,
    /// r.md #56: 秒表示用 `TempoMap` の世代キャッシュ ([`TempoMapCache`])。
    /// `arr_label_cache` と同じく view から (`&self`) 更新するので `RefCell`。
    pub(crate) tempo_map_cache: std::cell::RefCell<TempoMapCache>,
    /// r.md #129: plugin の Par の param 行の世代キャッシュ ([`PluginParamsPanelCache`])。
    /// `arr_label_cache` と同じく view から (`&self`) 更新するので `RefCell`。
    pub(crate) plugin_params_panels: std::cell::RefCell<PluginParamsPanelCache>,
    /// r.md #159: 自分の和音の世代キャッシュ (`AppData::own_chords`。ピアノロールが毎フレーム引く)。
    /// `arr_label_cache` と同じく view から (`&self`) 更新するので `RefCell`。
    pub(crate) own_chords_cache: std::cell::RefCell<crate::handler::chord_follow_view::OwnChordsCache>,
    /// GPU-side video thumbnail textures keyed by `VideoSourceId`.
    /// Written by the runner (P3.5) after a successful texture upload;
    /// read by `arrangement_view.rs` (P3.6) and passed to
    /// `ClipView.thumbnail`.
    /// 直近 `AppData::reset_song_scoped_state` が確定した `Song::project_id`
    /// (プロジェクト同一性の SSoT、v24)。同じ project の再読込ではキャッシュを
    /// 捨てないための照合用。`0` = 未確定。
    pub loaded_project_id: u64,
    pub video_texture_cache:
        std::collections::HashMap<common::model::VideoSourceId, daw_ui_renderer::TextureHandle>,
    /// v13: GPU-side image textures keyed by `ImageSourceId`.
    ///
    /// **main window の `Renderer` が払い出した handle だけ**を入れる
    /// (arrangement のクリップサムネイル用)。`TextureHandle` は renderer-local な
    /// id 空間なので、preview 側の handle を混ぜると別名衝突する (r.md #42)。
    /// preview の合成が使う画像テクスチャは `PreviewWindowState::image_textures`。
    pub image_texture_cache: std::collections::HashMap<
        common::model::ImageSourceId,
        daw_ui_renderer::TextureHandle,
    >,
    /// Snapped mouse hover beat inside the arrangement canvas. `None`
    /// outside the canvas. `arrangement_view::draw` updates it every
    /// frame using the current `SnapConfig`. Used by Split (E) so the
    /// split lands at the user's pointer (REAPER edit-cursor flavour)
    /// instead of the playhead (`docs/plan_audio_clip.md` §3.3).
    pub arrangement_hover_beat: Option<f64>,
    /// Same as above but **without** snap applied. Used by Alt+E
    /// (split with snap temporarily disabled).
    pub arrangement_hover_beat_raw: Option<f64>,
    /// `(track, clip)` index pair for the clip the mouse is currently
    /// over (or `None` outside any clip). Lets Split work without an
    /// explicit selection — hover over a clip, press `E`, and that
    /// clip is split. Falls back to the existing `selected_clips`
    /// when no clip is under the cursor.
    pub arrangement_hover_clip: Option<ClipKey>,
    /// アレンジで再生追従を止めるドラッグが進行中か (`ArrangementResponse.follow_paused_by_drag` の mirror)。
    /// 再生追従はこの間だけ**一時停止**する — 止めないと Scroll 追従が毎 tick 中央へ
    /// 引き戻し、端スクロールと綱引きになる。離せば追従が続く (解除はしない)。
    pub arrange_drag_active: bool,
    /// エディタの段のクリップのエディタ (Piano Roll / Audio Editor / Automation Editor) の中で
    /// 押したボタンを押したままか (`view::editor_panel` が毎フレーム鏡写し)。`arrange_drag_active` の
    /// エディタ版で、この間だけ再生追従を一時停止する (ノートを運ぶ端スクロールと綱引きにならないため)。
    pub clip_editor_drag_active: bool,
    /// `docs/plan_project_tabs.md` §5.6: クリップ Move / トラック並べ替えのドラッグ中か
    /// (`ArrangementResponse.xfer_drag_active` の mirror)。この間の Ctrl+Tab は
    /// 即切替ではなく `ui_ephemeral.pending_tab_switch` に積む。
    pub arrange_xfer_drag_active: bool,
    /// 同じく、ランチャーのセルを掴んでいるか (`launcher::carry_out` が書く。アレンジを畳んでいても効く)。
    pub cell_xfer_drag_active: bool,
    /// ポインタ下のトラック id (`ArrangementResponse.hovered_track` の
    /// mirror)。トラック paste の挿入先 (= マウス下トラックの直上) に使う。
    /// `arrangement_view::draw` が毎フレーム更新。ヘッダ列・クリップレーンどちらの
    /// 上でも同じトラック行を返す。
    pub arrange_hovered_track: Option<u32>,
    /// r.md #131: ポインタが **トラックヘッダ列** (名前 / M·S·R の行) の上にあるときだけ、そのトラック id
    /// (`ArrangementResponse.track_header_rects` から。master 行は `MASTER_TRACK_ID`)。`arrange_hovered_track` と
    /// 違いクリップレーン上では `None` — `Q` はヘッダ上ならトラックの無効化、レーン上ならクリップのミュート。
    pub arrange_hovered_header_track: Option<u32>,
    /// Arranger (section 帯) の画面 rect (`ArrangementResponse.arranger_rect` の mirror)。
    /// r.md #128: `R` がポインタ位置で「選択パートの範囲」 か「選択クリップの範囲」 かを
    /// 決めるのに読む。 `arrangement_view::draw` が毎フレーム更新。
    pub arrange_arranger_rect: daw_ui_renderer::Rect,
    /// ランチャー帯全体の画面 rect (`ArrangementResponse.launcher_pane_rect` の mirror)。
    /// `X` がポインタ位置で「帯の全体表示」 か「アレンジの全体表示」 かを決めるのに読む。
    /// `arrangement_view::draw` が毎フレーム更新。 帯が無ければ零 rect。
    pub launcher_pane_rect: daw_ui_renderer::Rect,
    /// ランチャー帯のセル格子の画面 rect (`ArrangementResponse.launcher_grid_rect` の mirror)。
    /// 帯の全体表示 (`fit_launcher_to_scenes`) が「全シーンを何 px に収めるか」 の唯一の根拠。
    /// `last_arrange_lanes_size` と同じ「レイアウト SSoT の実 rect を記録する」 idiom で、
    /// 零 rect は「未測定 / 畳まれている」 (fit を skip)。
    pub launcher_grid_rect: daw_ui_renderer::Rect,
    /// ミキサーでポインタ直下の strip の track id。`mixer_strips::draw`
    /// が毎フレーム更新 (arrangement の `arrange_hovered_track` と同 idiom)。`Q` が
    /// マウス直下のストリップを無効にするのに読む。
    pub mixer_hovered_track: Option<u32>,
    /// ミキサーでポインタ直下の **列** のトラック (ストリップに加えて、その上の格子と、トラックのレーンの列も。
    /// マスターのレーンは `None`)。`S` のソロとトラックの貼り付け (列の左に入る) が読む。`Q` は
    /// [`Self::mixer_hovered_track`] だけを見る (格子の上でトラックを無効にしない)。
    pub mixer_hovered_column: Option<u32>,
    /// `S` キーの直前の 1 打 (S S = エクスクルーシブソロの判定、`AppData::solo_key_tap`)。
    pub solo_tap: Option<SoloTap>,
    /// r.md #129: Mixer 帯の組み込み Comp / EQ のセクションで、いまカーソルが乗っている device id
    /// (常設帯 (GR / カーブ) と開いているセクションの両方)。`Q` がこれを見て、トラックの mute
    /// ではなく **その device の bypass** を切り替える (`handler::bypass_target`)。
    /// 算出は `view::strip_sections` の 1 か所、帯の外は `None`。
    pub mixer_hovered_native: Option<u64>,
    /// r.md #105 / #129: インスペクタ (Rack) で、いまカーソルが乗っている行の Q の宛先。
    /// `track_inspector` が毎フレーム更新。`Q` がこれを見て「選択 device があればそれら、
    /// 無ければこの行」を bypass 切替する (master の Limiter 行は Limiter の ON/OFF)。
    /// チェーン外 / インスペクタ非表示は `None`。
    pub inspector_hovered_row: Option<crate::handler::bypass_target::BypassTarget>,
    /// r.md #115: インスペクタの変調ラックで、 いまカーソルが乗っているモジュレーター
    /// (ヘッダ行 / 展開した本体) または routing 行。 `modulation_rack` が毎フレーム更新
    /// (`inspector_hovered_device` と同 idiom)。 `Q` がこれを見てバイパスを切り替える。
    pub inspector_hovered_mod: Option<ModRackHover>,
    /// r.md #129: マスターパネルで、いまカーソルが乗っているブロックの Q の宛先
    /// (組み込み Bus Comp / Tone EQ の device か Limiter)。`Q` がこれを見て切り替える。
    /// publish は `view::master_panel::draw` の 1 か所 (パネルを閉じても残らない)。
    pub master_panel_hovered: Option<crate::handler::bypass_target::BypassTarget>,
    /// r.md #129 (§10.14): SC Listen 中の Comp の device id。Option 1 個なので「プロジェクト内で
    /// 同時に 1 つ」が型で保証される。**聴き方の都合**で Song に書かず、保存も undo もしない。
    /// 書き込みと `AudioCommand::SetScListen` の送信は `handler::sc_listen::set_sc_listen` だけ。
    pub sc_listen_device: Option<u64>,
    /// r.md #151: Δ (差分試聴) 中の device id (ON にした順、`MAX_DELTA_DEVICES` まで)。**聴き方の都合**で
    /// Song に書かず、保存も undo もしない。書き込みと `AudioCommand::SetDeltaDevices` の送信は
    /// `handler::device_mix::set_delta_devices` だけ。
    pub delta_devices: Vec<u64>,
    /// r.md #129 (§11.2): 直近 `AudioCommand::SetDeviceScopes` で engine に送った device id
    /// (差分送信用)。respawn で clear し、次のフレームで再送する。session-only。
    pub device_scopes_sent: Vec<u64>,
    /// r.md #158: 前フレームにインスペクタが **見える所に** カーブを描いた EQ / Tone EQ の Par (上から、
    /// `MAX_DEVICE_SCOPES` まで)。書くのは `track_inspector::draw` だけ (変わったフレームだけ、lag-by-one)、
    /// 読むのは `AppData::wanted_device_scopes`。
    pub inspector_visible_eq_scopes: Vec<u64>,
    /// r.md #129 (§7.6): パラメーターのジェスチャーの**在席印**。所有者の面がこのフレームも
    /// 同じ param を描いたら入る。フレーム末の `view::param_gesture::sweep_param_gestures` が
    /// 見て、入っていない (= 描かれなくなった) gesture を閉じる (`scrub_gesture_seen` と同じ作り)。
    pub param_gesture_seen: std::collections::HashSet<(u32, common::model::AutomationTarget)>,
    /// ピアノロール grid 上のポインタ拍 (**ピアノロールの軸の拍**, snap 済)。
    /// ノート paste の配置位置に使う。`piano_roll` widget が毎フレーム更新、
    /// grid 外 / 非 piano-roll は `None`。
    pub pianoroll_hover_beat: Option<f64>,
    /// ピアノロール grid 上のポインタ拍を **song-absolute かつ snap なし**
    /// (= 生 beat) で mirror。`f` キー (PlayFromCursor) は
    /// song-absolute の grid で snap する必要があるため、`pianoroll_hover_beat`
    /// (snap 済) とは別に保持する。grid 外 / 非 piano-roll は `None`。
    pub pianoroll_hover_beat_song_raw: Option<f64>,
    /// ピアノロール grid 上のポインタ直下の note。`q` キーで「選択が無ければカーソル直下 note を
    /// mute」する対象解決に使う。`piano_roll` widget が `note_hit` で毎フレーム更新、
    /// grid 外 / note 外 / 非 piano-roll は `None`。
    pub pianoroll_hover_note: Option<crate::note_ops::NoteKey>,
    /// r.md #119: ピアノロール grid 上のポインタの鍵盤行 (MIDI pitch)。 Ctrl+A の 1 段目
    /// (その行の全ノート) が見る。 `piano_roll` widget が毎フレーム更新、 grid 外は `None`。
    pub pianoroll_hover_pitch: Option<u8>,
    /// inline 数値入力中の automation point (`Some` のとき
    /// `arrangement_view` が当該 point の rect に `text_input_at_focused`
    /// overlay を出す)。session-only / Undo・save 対象外。点をダブルクリック
    /// で `Some`、 確定 (Enter) / blur / Esc で `None`。
    pub editing_automation_point: Option<common::model::AutomationPointKey>,
    /// gui_01 #028 §7.3: 最後にユーザーが触った parameter。`A` キー
    /// shortcut で「対応 lane を所有 track に追加」 する source。
    /// session-only (起動 None、Undo / save 対象外)。
    pub last_touched_param: Option<TouchedParam>,
    /// r.md #10: `Home` の 2 段トグル state。 直前の `Home` が「先頭 (時間的に
    /// 最初) のクリップの頭」 へ飛んだなら `true`。 次の `Home` はこれを見て
    /// 1.1.1 (beat 0) へ戻す。 **live playhead 位置で判定しない**理由: 再生中は
    /// playhead が毎フレーム進むので位置比較では 2 度押しが成立しない
    /// (レビュー指摘)。 明示 seek (`seek_playhead_to`) / 停止で false にリセット
    /// され、 再生中の playhead poll では触らないので、 再生中でも確実にトグルする。
    pub(crate) home_toggle_at_first: bool,
    /// gui_01 #068: 前フレームに arrangement でホバーされた clip の
    /// `content_id` (= 連動ハイライトの active group 計算に使う held-value)。
    /// widget の `ArrangementResponse.hovered_clip` を毎フレーム解決して
    /// 保持する。 session-only。
    pub arrange_hover_content: Option<common::model::ContentId>,
    /// gui_01 #090: ポインタが今乗っている automation lane の key
    /// (`ArrangementResponse.hovered_automation_lane` を毎フレーム mirror)。
    /// Ctrl+A の「lane の全ポイント選択 → 全クリップへ段階拡大」振り分けに
    /// 使う。 `None` = clip 領域 / lane 外。 1 フレーム遅延だが pointer は
    /// 瞬間移動しないので実用上問題なし (= `arrange_hover_content` と同 idiom)。
    pub arrange_hovered_automation_lane: Option<common::model::AutomationLaneKey>,
    /// r.md #67: ピアノロールの note grid の表示範囲 `(拍数, 半音数)`。
    /// `piano_roll` widget が毎フレーム mirror する session-only 値 (project save に含めない)。
    ///
    /// 表示範囲は grid の px サイズ ÷ zoom で決まるので **view しか知らない**。 一方、
    /// カーソルキーで動かしたノートを画面内に追う処理は handler 側にある
    /// (`AppData::nudge_selected_notes_*`)。 そのために「今どれだけ見えているか」 だけを
    /// mirror する。 `None` = ピアノロールがまだ 1 度も描かれていない (追従しない)。
    pub pianoroll_viewport: Option<(f64, f32)>,
    /// `Some(target)` で Audio Editor (= clip ダブルクリックで開く波形
    /// 編集 view) が開いている。 エディタの段のクリップのタブが
    /// audio_editor view に切り替わる (`docs/plan_audio_clip.md` §3.10
    /// 「piano_roll の領域を流用」)。 `None` なら通常の Piano Roll が
    /// 表示される。 audio clip ダブルクリックで `Some` 化、 Esc / Audio
    /// Editor close で `None` に戻る。
    pub audio_editor_clip: Option<ClipKey>,
    /// `Some(target)` で Automation Editor が開いている (Piano Roll タブの中身を置き換える。
    /// Audio Editor とは排他)。 読むときは実在を確かめる
    /// [`AppData::automation_editor_target`] を通す。
    pub automation_editor_clip: Option<AutomationClipKey>,
    /// Automation Editor の本体上のポインタ位置 (窓ローカル拍、スナップ済み)。貼り付けの基準。
    /// 本体の外では `None`。
    pub automation_editor_hover_beat: Option<f64>,
    /// Automation Editor の本体の px/拍 (前のフレームに描いた値)。`Ctrl+U` の点の格子の `Adaptive` の段に使う
    /// (エディタの右クリックの「格子に揃える」と同じ段)。閉じたら `None`。
    pub automation_editor_px_per_beat: Option<f32>,
    /// ピアノロールの**対象 (target) クリップ**の focus ヒント。
    ///
    /// 選択そのものではない (選択の SSoT は `SelectionState::time` 1 本) —
    /// 「同時表示している MIDI クリップのうち、どれを編集の主対象にするか」 という
    /// カーソル位置に相当する。 凡例の行クリック (`SetPianoRollTargetClip`) で動き、
    /// 表示集合に居ない値は [`AppData::pianoroll_target_clip`] が無視するので stale で
    /// 壊れない。 `None` なら、出ている並びの先頭が対象になる。
    pub pianoroll_focus_clip: Option<ClipKey>,
    /// ピアノロールの歌詞の帯。session-only / Undo 対象外。
    pub lyric_strip: crate::handler::lyric_edit::LyricStrip,
    /// 歌詞タブで打っている欄 (打つまでは入らない)。`serial` は欄の鍵。
    pub lyric_sheet: Vec<crate::handler::lyric_edit::LyricEdit>,
    /// 欄を抜けて、曲に書けるのを待っている字 (打った順。`handler::lyric_edit`)。
    pub lyric_waiting: Vec<crate::handler::lyric_edit::LyricEdit>,
    /// 歌詞タブの欄を、欄の外から終わらせた回数。欄の id に入れて、替わったら新しい欄として始める。
    pub lyric_sheet_ended: u64,
    /// カーソルキーで動かし続けているノート (`handler::note_nudge`)。session-only / Undo 対象外。
    pub nudge_run: Option<crate::handler::note_nudge::NudgeRun>,
    /// Audio Editor 内のマウス hover 位置を **content-local** 拍 (content 原点 = 0。左端を trim した
    /// クリップでは窓の頭が 0 ではない) に変換した値。 audio_editor.rs が毎フレーム push、 マウスが
    /// waveform 領域外なら `None`。 E キー (split) と将来の波形クリック
    /// 系操作で「マウス位置を cursor として使う」 ために保持する。
    pub audio_editor_hover_beat_in_clip: Option<f64>,
    /// r.md #132: Audio Editor の波形の横倍率 (px / 拍)。 audio_editor.rs が毎フレーム mirror
    /// する session-only 値 (`0.0` = まだ描かれていない)。 倍率は波形領域の px 幅から決まる
    /// ので **view しか知らない**が、`Shift+E` のグリッド単位 (Adaptive はズームで変わる) は
    /// handler が求めるので、ここへ写す (`pianoroll_viewport` と同じ理由)。
    pub audio_editor_zoom_x: f32,
    /// ズームの履歴 (変える前の view)。 `Z` は横と縦で 1 つずつ、 ホイールボタンのドラッグは
    /// 両方の向きをまとめて 1 つ積む。 `X` が pop して 1 段ずつ戻し、
    /// 空になったら全体フィットに落ちる。 load / new / recovery で clear。
    pub(crate) arrange_zoom_history: Vec<ArrangeViewSnapshot>,
    /// `Z` 段階ズームの現在アンカー (直近 Z が適用した選択 + view + 段数)。
    /// 次の Z で選択 or view が食い違えば段階 0 (横) から仕切り直す。 session-only。
    pub(crate) arrange_zoom_anchor: Option<ArrangeZoomAnchor>,
    /// 縦ズーム (`Z` / 範囲へのズーム) がレーンを viewport 高に合わせて広げた**その行**。
    ///
    /// 拡大は `ui_prefs.automation_lane_row_overrides` に書くが、あの map には
    /// **fit (`X`) が縮めた行高**も同居する。 どちらが書いたかを持たずに map ごと
    /// 捨てると、fit で縮めたレーンが次の `Z` で model 高さへ跳ね上がる
    /// (実機報告「1 回目の Z でオートメーションレーンが高くなる」)。 誰が書いたかは
    /// ここが持つ。 session-only。
    pub(crate) zoom_lane_fill: Vec<common::model::AutomationLaneKey>,
    /// inspector の param セクション (title 下〜chain 上) の実描画高さ
    /// (px)。 immediate-mode なので「前フレームに測った高さ」を `scroll_area` の
    /// content_size として使う (= lag-by-one)。 描画末尾で実測値に更新。
    /// session-only (save / Undo 対象外)。
    pub inspector_body_h: f32,
    /// r.md #158 §6-1: インスペクタの本文高の「床」。本文が見えている下端 (`scroll offset + viewport 高`)
    /// より短くなったフレームでは、理由を問わず (帯 / Par の開閉に限らず、行が消えた等でも) その下端を床にし、
    /// scroll_area が offset を詰めない (= 末尾までスクロールした状態で畳んでも、押した見出しが下へずれない)。
    /// 上へスクロールすると床は下がって空白が消え、選択の主が変わるか本文が床に追いついたら捨てる
    /// (`InspectorScrollFloor::next`)。session-only。
    pub inspector_scroll_floor: Option<crate::state::inspector_view::InspectorScrollFloor>,
    /// r.md #129: Rack の Par パネルの実測高 (px、前フレーム測定値、`RackPanelKey` ごと)。
    /// 開いた行の直下に確保する高さに使う (lag-by-one)。plugin / 映像 FX / VOICEVOX / 字幕 / Transform の Par だけが入る
    /// (native と Limiter の Par は式で決まる)。実測値 `0.0` もそのまま保持する。session-only。
    pub rack_panel_heights: std::collections::HashMap<common::model::RackPanelKey, f32>,
    /// auto-fit (`X` キー / `Fit` ボタン / SelectClip 経由) で参照する piano_roll
    /// grid 領域サイズ (px)。`view::root` / `view::editor_panel` が piano_roll タブ
    /// 描画時に毎フレーム書き込む。0 は「未測定」フラグ扱い (auto-fit を skip)。
    pub last_pianoroll_grid_size: (f32, f32),
    /// それを測ったときに出ていた帯 (`AppData::pianoroll_bands`)。
    pub pianoroll_measured_bands: (bool, bool),
    /// piano_roll がまだ一度も描画されていない (= `last_pianoroll_grid_size` 未測定)
    /// 状態か、グリッドが小さすぎる間に auto-fit が要求された場合に立つフラグ。 合わせられる grid_size が
    /// 確定したフレームの Edit 内で消費 → `fit_piano_roll_to_clip` を再実行する。
    /// これが無いと「Piano Roll タブ未表示で clip を選択 → タブを開いても fit
    /// されない、 2 回目以降のみ fit」 という初回 fit 喪失バグになる。
    /// 描くまでに開くクリップが替わったら捨てる (替わった先の、覚えてある表示を上書きしない)。
    pub pending_pianoroll_fit: Option<PendingFit>,
    /// r.md #63: arrangement widget が分割した **`lanes` Rect の実寸** (px)。
    /// ruler と Arranger (section) 帯を除いた、 track 行が実際に描かれ scissor される領域。
    /// `last_pianoroll_grid_size` と同じ「レイアウト SSoT が返した実 rect を記録する」 idiom で、
    /// widget が毎フレーム書き込む。 `0.0` は「未測定」 (auto-fit を skip)。
    ///
    /// **式で再導出しないこと**。 以前は widget 側が `area.h - RULER_H` と独立に計算しており、
    /// Arranger 帯 18px を引き忘れて `X` の全体表示が常に下へはみ出していた。
    pub last_arrange_lanes_size: (f32, f32),
    /// r.md #63: arrangement widget がこのフレームに縦へ積んだ行の一覧 (描画順、 culling 前)。
    /// `X` の全体表示 / `Z` の縦ズームが行数・行高・行の content-Y を引く唯一の根拠
    /// (= 可視 track / 展開 lane の集合をモデルから再導出しない)。 widget 未描画なら空。
    pub last_arrange_rows: Vec<crate::widgets::arrangement::ArrangementRow>,
    /// r.md #110: `SC` パネルを展開中の device (plugin 行の直下に port ごとの配線を出す)。
    pub open_sidechain_panel: Option<u64>,
    /// r.md #158: `Out▾` で出力 (パラアウト) のパネルを展開中の device (plugin 行の直下に展開と port ごとの宛先)。
    pub open_aux_out_panel: Option<u64>,
    /// 名前を編集中の対象 (トラック / セクション / クリップ / Parallel・chain / 列見出し)。`Some` の間、その対象の
    /// 描画位置に入力欄を重ねる (`view/rename_input.rs`)。始める / 打つ / 確定 / 取消は `handler/rename.rs`
    /// (`AppData::begin_rename` …)、全部まとめて降ろすのは `ProjectState::cancel_inline_renames`。
    pub inline_rename: Option<InlineRename>,
    /// v18 (`docs/plan_track_clip_color.md`): color_picker (gui_01 #058) の
    /// 開いている編集対象 (track / clip / automation lane / automation clip / section /
    /// scene)。`None` で非表示。`open_color_picker` で `Some` に、`close_color_picker`
    /// (dismiss / 対象消失) で `None` に戻す。
    pub color_picker_target: Option<ColorPickerTarget>,
    /// color_picker overlay の anchor 矩形 (popup を出す基準位置)。開いた場所
    /// (右クリックした header / clip rect、inspector のスウォッチ rect) を保持し、
    /// どの view から開いても同じ位置に popup が出るようにする。
    pub color_picker_anchor: Option<daw_ui_renderer::Rect>,
    /// gui_01 #071: 空きレーン右クリック (空きレーン右クリック SecondaryClickEmpty)
    /// で開く clip 生成コンテキストメニューの stash。`Some((track_id, snap 済み beat,
    /// 右クリック viewport pos))` の間、毎フレーム `ui.context_menu_at` で `pos` に
    /// メニューを描画する (color_picker overlay と同 idiom)。on_select (= Text クリップ
    /// 生成) で `None` に戻す。
    pub clip_create_menu: Option<(u32, f64, (f32, f32))>,
    /// 上記メニューの 1-shot open trigger。`SecondaryClickEmpty` 受信 Edit で `true` に
    /// し、overlay が `open_at = Some(pos)` を 1 フレームだけ渡したら `false` に戻す
    /// (毎フレーム `Some` を渡すと outside-click で閉じても翌フレーム再 open するため)。
    pub clip_create_menu_open: bool,
    /// Arranger セクション帯の右クリックメニュー stash `(section_id, 右クリック pos)`。
    /// `SecondaryClickSection` 受信で set、 overlay が pos にメニュー (ループ / 帯削除 /
    /// 範囲削除) を描画、 on_select で `None` に戻す (`clip_create_menu` と同 idiom)。
    pub section_menu: Option<(u32, (f32, f32))>,
    /// 上記セクションメニューの 1-shot open trigger (`clip_create_menu_open` と同 idiom)。
    pub section_menu_open: bool,
    /// **いま開いている undo bracket の所有者** (`None` = idle)。
    ///
    /// インスペクタ / レーン既定値 / 変調深さ / 変調ラック / グループ変換の
    /// スクラブは、どれも `Song` を毎フレーム書くので 1 本の gesture に束ねる。
    /// 追跡側を面ごとに分けていた頃は、`SongDoc` の bracket が 1 本しか無いのに
    /// tracker が 5 本あり「A が開けたまま B が閉じる」が黙って作れた。
    /// 出入りは [`crate::view::scrub_gesture`] だけを通す。 session-only。
    pub scrub_gesture: Option<ScrubGesture>,
    /// [`Self::scrub_gesture`] の所有者が **今フレームも自分を描いたか**。
    ///
    /// 毎フレーム末に [`crate::view::scrub_gesture::sweep`] が見て、描かれて
    /// いなければ gesture を閉じる。開始と終了の対に頼ると、欄が画面から消えた
    /// (選択が変わる / パネルが閉じる / トラックが削除される) ときに終了が
    /// 来ず、**以降の編集が全部 1 undo step へ束ねられ続ける**。
    pub scrub_gesture_seen: bool,
    /// docs/plan_modulation.md §3: true while an envelope-follower attack /
    /// release scrub is being dragged. The scrub mutates the value + marks
    /// dirty each frame but defers the (recompiling) `flush_song_sync`
    /// to the drag-end edge, avoiding a per-frame LoadSong storm.
    ///
    /// **undo bracket のエッジ検出には使わない** — それは
    /// [`Self::scrub_gesture`] ([`ScrubGesture::ModRack`]) が持つ。ここは
    /// `SetModFollowerScrubbing` が記録する事実だけ。
    pub mod_follower_scrub_active: bool,
    /// docs/plan_modulation_routing_redesign.md §6: the `ModSource` currently
    /// **armed** for assignment (Bitwig 流). `Some(id)` ⇒ every modulatable
    /// inspector param control shows depth-drag edit mode (`scrubable_number_at`
    /// の `Modulation::edit`); dragging a control assigns / sets that source's
    /// depth on the control's target. `None` ⇒ controls show existing routings
    /// (entries + live tick) but aren't editable. session-only (not persisted).
    pub armed_mod_source: Option<u32>,
    /// the set of `ModSource`s whose inspector row is **expanded** to its
    /// full Bitwig 風グラフィカルエディタ (MSEG curve canvas / Steps grid / LFO·Random
    /// preview + 全コントロール). **Multi-expand** — 複数同時に開ける (Bitwig 同様)。
    /// 行頭の disclosure (r.md #74 で `view::disclosure` へ一本化。 rack 行は縦積みで
    /// 中身が下に開くので開示軸 Block = 折り畳み中 ▶ / 展開中 ▼) クリックで toggle。
    /// session-only (not persisted)。
    pub expanded_mod_sources: std::collections::HashSet<u32>,
    /// 足したばかりのモジュレーター。インスペクタが見える所まで送ったら `None` に戻す。
    pub reveal_mod_source: Option<u32>,
    /// 「＋ Send」 ボタンで開く宛先トラックピッカーの状態。 `Some` の間
    /// modal が開いており、 宛先選択 or 閉じる操作で `None` に戻る。
    /// plugin picker の `is_plugin_picker_open` と同 idiom。
    pub send_picker: Option<SendPickerState>,
    /// 字幕のフォントピッカー。`Some` の間 modal が開いている (フォントの一覧は `UiEphemeral::font_picker_families`)。
    pub font_picker: Option<crate::app_types::FontPickerState>,
    /// r.md #157: コードトラックの帯のポップアップ / 右クリックメニュー / 帯の位置の mirror。
    pub chord_band: crate::state::chord_band::ChordBandEphemeral,
    /// 開いているストラム / ヒューマナイズのパネル。
    pub note_shape: Option<crate::handler::note_shape::NoteShapeSession>,
    /// 内蔵 FM シンセの音色の一覧 / 保存の画面。
    pub fm4_preset: crate::state::fm4_preset::Fm4PresetUi,
}

/// ソロを切り替えた `S` キーの 1 打 ([`ProjectEphemeral::solo_tap`])。
#[derive(Debug, Clone, Copy)]
pub struct SoloTap {
    pub track: u32,
    pub at: std::time::Instant,
    /// その 1 打の undo step (2 打目が入る先)。
    pub step: crate::state::EditScope,
}

/// 改名の入力欄を出す面 ([`InlineRename::surface`])。トラック名と列見出しは 2 か所 (アレンジ / ランチャーの帯と
/// Mixer) に同じ対象が出るので、始めた面にだけ入力欄を出す (両方に出すと、後から描いた方がフォーカスを取り、押した
/// 覚えの無い方の欄で打つことになる)。ランチャーのセルも帯と Mixer の格子の両方に出る。対象が 1 か所にしか出ないもの
/// (セクション / アレンジのクリップ / chain) は `Header`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenameSurface {
    /// アレンジのトラックヘッダ / ランチャーの帯 (ダブルクリック / 右クリックメニューの Rename / カーソルが Mixer の外の F2)。
    Header,
    /// Mixer の strip の名前 / 格子の列見出し (ダブルクリック / 右クリックメニューの Rename / カーソルが Mixer の上の F2)。
    Mixer,
}

/// 名前を編集中の対象 ([`ProjectEphemeral::inline_rename`])。どれも安定 id (並べ替え / 削除で別の対象にすり替わらない)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenameTarget {
    Track(u32),
    /// Arranger のセクション帯。
    Section(u32),
    Clip(ClipKey),
    /// オートメーションのクリップ (アレンジのレーン / ランチャーのレーン行のセル)。
    AutomationClip(AutomationClipKey),
    /// インスペクタの Parallel (device id)。
    Parallel(u64),
    /// Parallel の中の chain (chain id)。
    Chain(u64),
    /// ランチャーの列見出し (`Scene::id`)。
    Scene(u32),
    /// カメラのショット (`Shot::id`)。
    Shot(u32),
}

/// inline 改名 1 件: 対象・入力欄の文字列 (確定するまで Song には書かない)・入力欄を出す面。
///
/// **同時に編集するのは 1 つだけ** — 状態を種類ごとに持っていた頃は、取消 / undo / 対象の消滅 / 面の判定のたびに
/// 種類を列挙し、列挙から漏れた種類 (chain 名) で入力欄が画面外に出ると Delete が削除に化けていた。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineRename {
    pub target: RenameTarget,
    pub text: String,
    pub surface: RenameSurface,
}

impl RenameTarget {
    /// クリップを、ランチャーのセルとして指す住所 (実際にセルかは引いて確かめる)。クリップでなければ `None`。
    #[must_use]
    pub(crate) fn cell(self) -> Option<crate::event_launcher::LauncherCellKey> {
        use crate::event_launcher::LauncherCellKey;
        match self {
            Self::Clip(k) => Some(LauncherCellKey::Track(k)),
            Self::AutomationClip(k) => Some(LauncherCellKey::Lane(k)),
            _ => None,
        }
    }

    /// 確定した編集の履歴ラベル (r.md #29、`AppEvent::CommitRename`)。
    #[must_use]
    pub fn undo_label(self) -> &'static str {
        match self {
            Self::Track(_) => "トラック名変更",
            Self::Section(_) => "セクション名変更",
            Self::Clip(_) => "クリップ名変更",
            Self::AutomationClip(_) => "オートメーションクリップ名変更",
            Self::Parallel(_) | Self::Chain(_) => "名前変更",
            Self::Scene(_) => "シーン名変更",
            Self::Shot(_) => "ショット名変更",
        }
    }
}

impl ProjectEphemeral {
    /// `target` を `surface` に出す入力欄で編集中なら、その入力欄の文字列 (view が入力欄を描くかの判定)。
    #[must_use]
    pub fn renaming(&self, target: RenameTarget, surface: RenameSurface) -> Option<&str> {
        self.inline_rename.as_ref().filter(|r| r.target == target && r.surface == surface).map(|r| r.text.as_str())
    }
}

/// 1 タブぶんの全状態。`AppData::cur` (いま見えているタブ) か `Tabs::parked` に居る。
pub struct ProjectState {
    /// タブの住所 (プロセス生存中に再利用しない、`docs/plan_project_tabs.md` §1.1)。
    pub key: ProjectKey,
    /// Song 文書 + undo/redo + dirty/epoch (編集は `SongDoc::edit` 経由のみ)。
    pub song_doc: SongDoc,
    /// 再生 / metering / export 進行。
    pub transport: TransportState,
    /// 選択集合 (clip / note / automation / track / section) + last-wins tier。
    pub selection: SelectionState,
    /// メディア import staging / decode cache。
    pub media: MediaState,
    /// MIDI 録音 / step 入力 / param gesture 録音。
    pub recording: RecordingState,
    /// r.md #87: クリップランチャーの一時状態 (フォーカス / hover / MIDI Learn 待ち)。曲の中身は `Song`、見方の都合は
    /// `ProjectView` なので、ここは **保存しないもの**だけ。
    pub launcher: LauncherUiState,
    /// r.md #54: 範囲ラウドネス解析の進行とレポート (session-only)。
    pub loudness: LoudnessState,
    /// r.md #157: コードの試聴 / voicing / 検出 / 録音 (`handler::chord_audition` ほか)。
    pub chord_tools: super::chord_tools::ChordToolsState,
    /// r.md #165: 開いたときに読み込めなかったもの (集めている途中 / 出している一覧)。session-only。
    pub load_report: super::load_report::LoadReport,
    /// 子プロセスとの帳簿 (device_id keyed)。
    pub pipc: ProjectIpc,
    /// VOICEVOX / 口パクの per-project 状態。
    pub pvv: ProjectVoicevox,
    /// View 構成 (zoom / scroll / snap / panel)。
    pub view: ProjectView,
    /// カメラのショットを画面に当てている間の、元の見方。ある間の保存はこちらを書く (サイドパネルは
    /// [`UiPrefs::side_base`](super::UiPrefs::side_base))。
    pub view_base: Option<super::camera::ScreenState>,
    pub camera: super::camera::CameraState,
    /// 一時 UI 状態 (hover / rename / scrub / テクスチャキャッシュ)。
    pub peph: ProjectEphemeral,
}

impl ProjectState {
    /// inline リネームの入力欄が出ているか。`AppData::edit_surface` の手順 0 はこの述語で「リネーム中はどの面も
    /// 対象にしない」を決める (入力欄が画面外へ出た瞬間 (スクロール) に typing lock が外れて Delete が編集面へ抜けない
    /// ように)。
    #[must_use]
    pub fn inline_rename_active(&self) -> bool {
        self.peph.inline_rename.is_some()
    }

    /// 編集中の rename を取り消す (確定はしない)。Esc / undo / 曲の差し替えの口。
    pub fn cancel_inline_renames(&mut self) {
        self.peph.inline_rename = None;
    }

    /// このタブの**書き出し / 解析**が進行中か (WAV / video 書き出し・範囲ラウドネス解析)。
    /// 意味と使い分けは [`crate::app::AppData::export_or_analysis_busy`] (いまのタブ) が正本。
    /// 裏のタブも同じ述語で見る (`any_tab_export_or_analysis_busy`)。
    #[must_use]
    pub fn export_or_analysis_busy(&self) -> bool {
        self.transport.pending_video_export.is_some()
            || self.transport.export_stage.is_some()
            || self.loudness.phase.is_busy()
    }

    /// このタブが engine のオフライン描画を占有しているか (書き出し / 解析 / Bounce / Glue)。
    /// 意味は [`crate::app::AppData::offline_render_busy`] (いまのタブ) が正本。
    #[must_use]
    pub fn offline_render_busy(&self) -> bool {
        self.export_or_analysis_busy() || self.pipc.pending_clip_fx_bounce.is_some() || self.pipc.pending_glue_bake.is_some()
    }

    /// オフライン描画を走らせているか、始めるのを待っているか (`AppData::refuse_render` が他のタブを見る)。
    #[must_use]
    pub fn holds_offline_render(&self) -> bool {
        self.offline_render_busy() || self.transport.pending_render.is_some() || self.pipc.pending_vocal_synth_bounce.is_some()
    }

    /// 空の Untitled プロジェクト (起動時 / `Ctrl+N` の新しいタブ)。
    #[must_use]
    pub fn new_untitled(key: ProjectKey) -> Self {
        let mut song = Song::default();
        // **id は必ず allocator から採る。** `Track::default()` の `id` は
        // 「未採番」の sentinel (0) で、0 を実トラックの住所として使うと
        // `RowKey::packed()` が 0 になり、`audio_bridge` の「空きスロット =
        // row_key 0」規約と衝突する (= ランチャーの走行状態が 1 行も GUI へ
        // 届かず、セルの進捗が永久に出ない)。起動直後の 1 本目でそれを踏んでいた。
        let first_track_id = song.alloc_track_id();
        song.tracks.push(track_with(|t| t.id = first_track_id));
        // 初期プロジェクトにも安定 project_id を採番する
        // (clipboard の同一プロジェクト判定用)。
        song.ensure_project_id();
        Self::from_song(key, song)
    }

    /// `song` を中身にした新しい project 状態 (view / 帳簿は空)。
    #[must_use]
    pub fn from_song(key: ProjectKey, song: Song) -> Self {
        let initial_peak_display = vec![(0.0, 0.0); song.tracks.len()];
        Self {
            key,
            // r.md #54: 解析はセッション限りなので既定 (Idle / レポート無し)。
            loudness: LoudnessState::default(),
            chord_tools: super::chord_tools::ChordToolsState::default(),
            load_report: super::load_report::LoadReport::default(),
            song_doc: SongDoc::new(song),
            transport: TransportState::new(initial_peak_display),
            selection: SelectionState::default(),
            media: MediaState {
                audio_source_cache: AudioSourceCache::new(),
                video_thumbnail_rgba: std::collections::HashMap::new(),
                pending_thumbnail_uploads: Vec::new(),
                image_source_bgra: std::collections::HashMap::new(),
                pending_image_uploads: Vec::new(),
                reload_on_show: false,
                asset_decode: None,
                load_progress: None,
                load_progress_label: "",
            },
            recording: RecordingState {
                recording_mode: common::model::RecordingMode::default(),
                requested: false,
                live: false,
                count_in_bars: 0,
                midi_recording_active_notes: std::collections::HashMap::new(),
                holds_singing: false,
                ended_by_render: false,
                monitor_notes: std::collections::HashMap::new(),
                metronome_enabled_pre_recording: None,
                midi_learn_target: None,
                active_param_gestures: std::collections::HashMap::new(),
                param_recordings: std::collections::HashMap::new(),
                automation_step: None,
                automation_seek: None,
                last_sent_recording_lanes: std::collections::HashSet::new(),
                preview_note: None,
                nudge_audition: None,
                drag_audition: None,
                step_input: false,
                step_run: None,
                step_size_beats: DEFAULT_NOTE_DURATION,
                snap_live_input: false,
                audio_takes: Vec::new(),
                next_audio_take_id: 1,
                audio_rec_region: None,
                deferred_audio_takes: Vec::new(),
                recorded_rows: Vec::new(),
                fired_before_recording: Vec::new(),
                unwritten_takes: Vec::new(),
                cell_takes: crate::state::cell_take::CellTakes::default(),
            },
            // r.md #87: ランチャーの一時状態 (フォーカス / hover / MIDI bind)。
            launcher: LauncherUiState::default(),
            pipc: ProjectIpc {
                ara_doc_cache: std::collections::HashMap::new(),
                ara_pcm_materialized: std::collections::HashMap::new(),
                plugin_param_values: std::collections::HashMap::new(),
                plugins_with_gestures: std::collections::HashSet::new(),
                inferred_plugin_gestures: std::collections::HashSet::new(),
                plugin_params: PluginParamTable::default(),
                plugin_key_names: std::collections::HashMap::new(),
                key_names_shown_device: None,
                loaded_devices: std::collections::HashMap::new(),
                pending_clip_fx_bounce: None,
                bounce_batch: None,
                pending_glue_bake: None,
                pending_vocal_synth_bounce: None,
                pending_vocal_synth_export: std::collections::HashSet::new(),
                vocal_synth_request: 0,
                reinit_request: 0,
                bake_reinit: None,
                open_plugin_guis: std::collections::HashMap::new(),
                pending_plugin_loads: std::collections::HashMap::new(),
                last_sent_loading_devices: std::collections::BTreeSet::new(),
                sent_live_tracks: std::collections::HashMap::new(),
                failed_plugin_loads: std::collections::HashMap::new(),
                pending_added_plugin_finalize: std::collections::HashMap::new(),
                gui_open_requests: Vec::new(),
                pending_state_queue: std::collections::VecDeque::new(),
                state_request_sent_at: None,
                awaited_state_request: None,
                states_so_far: Vec::new(),
                answer_wait: None,
                last_state_request: 0,
                guard_pending_action: None,
                state_request_plugin_edits: 0,
                plugin_state_baseline: Default::default(),
                hybrid_marks_due: false,
                sent_wired_inputs: Default::default(),
                ports_due: Default::default(),
                unreported_check_passed: false,
                quit_hold: Default::default(),
                last_synced_epoch: 0,
            },
            pvv: ProjectVoicevox {
                lipsync_gen: 0,
                lipsync_settling: false,
                lipsync_due: std::collections::BTreeSet::new(),
                lyric_readings_due: false,
                sung_contents: std::collections::HashSet::new(),
                lipsync_inflight: std::collections::HashMap::new(),
                lipsync_fingerprints: std::collections::HashMap::new(),
                lipsync_guessed: std::collections::BTreeSet::new(),
                voicevox_synth_status: std::collections::HashMap::new(),
                voicevox_metadata_sent: std::collections::HashMap::new(),
                priority_sent: std::collections::HashMap::new(),
            },
            view_base: None,
            camera: super::camera::CameraState::default(),
            view: ProjectView {
                look: super::camera::ScreenLook::default(),
                locked_pr_tracks: std::collections::HashSet::new(),
                last_note_duration_beats: DEFAULT_NOTE_DURATION,
                editor_snap_enabled: true,
                editor_snap_choice: crate::view::snap::CHOICE_EDITOR_DEFAULT,
                arrange_snap_enabled: true,
                arrange_snap_choice: crate::view::snap::CHOICE_ARRANGE_DEFAULT,
                snap_on_draw: false,
                plugin_editor_windows: std::collections::HashMap::new(),
                plugin_editor_panels: std::collections::HashMap::new(),
                // r.md #87: 0 = 未設定 → widget が既定幅を使う。
            },
            peph: ProjectEphemeral {
                arr_label_cache: std::cell::RefCell::default(),
                tempo_map_cache: std::cell::RefCell::default(),
                plugin_params_panels: std::cell::RefCell::default(),
                own_chords_cache: std::cell::RefCell::default(),
                loaded_project_id: 0,
                video_texture_cache: std::collections::HashMap::new(),
                image_texture_cache: std::collections::HashMap::new(),
                arrangement_hover_beat: None,
                arrangement_hover_beat_raw: None,
                arrangement_hover_clip: None,
                arrange_drag_active: false,
                clip_editor_drag_active: false,
                arrange_xfer_drag_active: false,
                cell_xfer_drag_active: false,
                arrange_hovered_track: None,
                arrange_hovered_header_track: None,
                arrange_arranger_rect: daw_ui_renderer::Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
                launcher_pane_rect: daw_ui_renderer::Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
                launcher_grid_rect: daw_ui_renderer::Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
                mixer_hovered_track: None,
                mixer_hovered_column: None,
                solo_tap: None,
                mixer_hovered_native: None,
                inspector_hovered_row: None,
                inspector_hovered_mod: None,
                master_panel_hovered: None,
                sc_listen_device: None,
                delta_devices: Vec::new(),
                device_scopes_sent: Vec::new(),
                inspector_visible_eq_scopes: Vec::new(),
                param_gesture_seen: std::collections::HashSet::new(),
                pianoroll_hover_beat: None,
                pianoroll_hover_beat_song_raw: None,
                pianoroll_hover_note: None,
                pianoroll_hover_pitch: None,
                editing_automation_point: None,
                last_touched_param: None,
                home_toggle_at_first: false,
                arrange_hover_content: None,
                arrange_hovered_automation_lane: None,
                pianoroll_viewport: None,
                audio_editor_clip: None,
                automation_editor_clip: None,
                automation_editor_hover_beat: None,
                automation_editor_px_per_beat: None,
                pianoroll_focus_clip: None,
                lyric_strip: Default::default(),
                lyric_sheet: Vec::new(),
                lyric_waiting: Vec::new(),
                lyric_sheet_ended: 0,
                nudge_run: None,
                audio_editor_hover_beat_in_clip: None,
                audio_editor_zoom_x: 0.0,
                arrange_zoom_history: Vec::new(),
                arrange_zoom_anchor: None,
                zoom_lane_fill: Vec::new(),
                inspector_body_h: 800.0,
                inspector_scroll_floor: None,
                rack_panel_heights: std::collections::HashMap::new(),
                last_pianoroll_grid_size: (0.0, 0.0),
                pianoroll_measured_bands: (false, false),
                pending_pianoroll_fit: None,
                last_arrange_lanes_size: (0.0, 0.0),
                last_arrange_rows: Vec::new(),
                open_sidechain_panel: None,
                open_aux_out_panel: None,
                inline_rename: None,
                color_picker_target: None,
                color_picker_anchor: None,
                clip_create_menu: None,
                clip_create_menu_open: false,
                section_menu: None,
                section_menu_open: false,
                scrub_gesture: None,
                scrub_gesture_seen: false,
                mod_follower_scrub_active: false,
                armed_mod_source: None,
                expanded_mod_sources: std::collections::HashSet::new(),
                reveal_mod_source: None,
                send_picker: None,
                font_picker: None,
                chord_band: crate::state::chord_band::ChordBandEphemeral::default(),
                note_shape: None,
                fm4_preset: crate::state::fm4_preset::Fm4PresetUi::default(),
            },
        }
    }
}
