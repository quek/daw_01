//! IPC control-plane protocol (`docs/plan_arch_refactor.md` §3)。
//!
//! # 設計原則
//!
//! - **宛先は型で表現する**: gui→audio は [`AudioCommand`]、audio→gui は
//!   [`AudioEvent`]、gui→plugin_host は [`PluginCommand`]、plugin_host→gui は
//!   [`PluginEvent`]。pipe の read/write を型パラメータで縛ることで、誤配送・
//!   「相手が無視する variant の no-op arm 列挙」・無駄 decode が構造的に消える。
//! - **device のアドレスは安定 id (`PluginInstance::id`, u64) 一本**:
//!   `(track, device_index)` の positional addressing は廃止。reorder / 削除で
//!   参照が壊れる class のバグ (3 プロセス貫通の再キー儀式、stale callback) を
//!   構造的に排除する。旧 `ReorderChain` message は不要になり削除。
//! - **プロジェクト (= タブ) は [`ProjectKey`] で名指しする** (`docs/plan_project_tabs.md` §1):
//!   `device_id` / `track_id` / clip id は Song 内でしか一意でない (project ごとに 1 から
//!   採番) ので、複数プロジェクトを同時に開く以上、Song 由来の名前を運ぶ message は
//!   すべて `project` を組で運ぶ。プラグインは [`DeviceAddr`] (`project` + `device_id`)。
//! - **wire に MB 級 blob を載せない**: `LoadSong` の `Song` は
//!   `PluginInstance` の手書き bincode impl により `state` / `controller_state` / `ara_archive` を
//!   構造的に除外する (常に小さい全量 snapshot)。blob が必要な操作は専用
//!   message (`SetSlotPlugin.initial_state` / `SetupAraDocument.archive` /
//!   `AllPluginStates`) が個別に運ぶ。
//! - **ビルド世代を handshake で検証する**: 子は Hello に
//!   [`PROTOCOL_FINGERPRINT`] を載せ、親は不一致なら明示 fail する
//!   (「protocol 変更後に古い実行ファイルが decode 失敗 → 無音 → 同じ物を respawn」
//!   という診断困難な事故の構造的対策)。fingerprint は wire を渡る source
//!   file 群の content hash (common/build.rs) なので、protocol 未変更の
//!   再ビルドでは変わらない。

use bincode::{Decode, Encode};

use crate::model::ParamKey;
use crate::plugin_format::PluginFormat;

/// r.md #36: プラグインエディタ窓 ↔ daw_gui 間で運ぶキーの組み合わせ。
///
/// **仮想キーコード (`VK_*` の番号) + 修飾フラグ** で運ぶ。キー名と操作の対応表は daw_gui の `SHORTCUTS` 側
/// 1 箇所に閉じ込め、plugin-host は番号を X の keysym へ引き直して比べるだけで、キーの意味は持たない
/// (`daw_plugin_host::editor_keys`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Encode, Decode)]
pub struct KeyChord {
    /// 仮想キーコード (`VK_SPACE` = 0x20 等)。
    pub vk: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// 開いているプロジェクト (= タブ) の住所 (`docs/plan_project_tabs.md` §1.1)。
///
/// daw_gui が採番する単調増加の u64 で、**プロセス生存中に再利用しない** (閉じたタブへの
/// 遅延メッセージが新しいタブへ誤配送されない)。`0` は未割当 sentinel。
///
/// `Song::project_id` (ファイルに永続化されるランダム u64) とは別物 — あちらは
/// 「同じファイルか」(clipboard の link / copy 判定、engine の song-scoped state の
/// リセット判定) を表し、こちらは「どのタブか」を表す。同じファイルを 2 タブで開いても
/// `ProjectKey` は別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Encode, Decode)]
pub struct ProjectKey(pub u64);

impl ProjectKey {
    /// 未割当 sentinel。shmem の空きスロット印にも使う。
    pub const NONE: ProjectKey = ProjectKey(0);

    #[must_use]
    pub fn is_some(self) -> bool {
        self.0 != 0
    }
}

/// プラグインインスタンスの住所 (`docs/plan_project_tabs.md` §1.2)。
///
/// `device_id` (= `PluginInstance::id`) は Song 内でしか一意でない (`IdAllocators` が
/// project ごとに 1 から採番する) ので、プロセス境界では必ず [`ProjectKey`] と組で運ぶ。
/// daw_plugin_host の帳簿はこの組で引く。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Encode, Decode)]
pub struct DeviceAddr {
    pub project: ProjectKey,
    pub device_id: u64,
}

impl DeviceAddr {
    #[must_use]
    pub const fn new(project: ProjectKey, device_id: u64) -> Self {
        Self { project, device_id }
    }
}

/// plugin_host が `SetSlotPlugin` ごとに採番する **一意な** インスタンス番号
/// (`docs/plan_project_tabs.md` §1.3)。`ProcessData` shmem 名の incarnation と同じ値。
///
/// **worker dispatch (`WorkerBridge.channels[i].task`) と `MetricsBridge` の per-plugin slot は
/// これで引く** — どちらも「1 ワードで instance を名指しする」必要があり、`DeviceAddr`
/// (2 ワード) をそのまま atomic に載せられない。再利用されないので、閉じたタブの
/// instance を新しい instance と取り違えることも無い。起こし直した host の番号とも重ならない (host は、起きた時刻から
/// 数え始める) ので、前の host の登録が残っていても、別の instance は走らない。`0` = 未割当。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Encode, Decode)]
pub struct InstanceToken(pub u64);

impl InstanceToken {
    pub const NONE: InstanceToken = InstanceToken(0);
}

/// wire を渡る型を定義する source file 群の content hash (FNV-1a 64bit)。
/// `common/build.rs` がコンパイル時に計算する。Hello handshake で照合し、
/// 「ビルド世代の混在」(= bincode enum discriminant のズレによる silent
/// misdecode) を接続時に検出する。
pub const PROTOCOL_FINGERPRINT: u64 = match u64::from_str_radix(env!("DAW_PROTOCOL_FINGERPRINT"), 16) {
    Ok(v) => v,
    Err(_) => panic!("DAW_PROTOCOL_FINGERPRINT must be a hex u64 (set by build.rs)"),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum ChildKind {
    Audio,
    PluginHost,
}

impl ChildKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChildKind::Audio => "audio",
            ChildKind::PluginHost => "plugin_host",
        }
    }
}

/// CLAP `render` extension mode. Sent to the plugin host via
/// `PluginCommand::SetRenderMode` so it can call
/// `clap_plugin_render.set` on every loaded plugin.
///
/// `Realtime` is the default — plugins should optimise for low latency.
/// `Offline` is set during WAV export so plugins are free to use higher
/// quality / non-realtime algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum RenderMode {
    Realtime,
    Offline,
}

/// 入力が止んだ後に、プラグインの音が続く長さ (プラグインの答え)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Encode, Decode)]
pub enum TailLength {
    /// 答えない (LV2 に口は無く、CLAP では任意の拡張。VST3 は、答えない物も 0 を返す)。
    #[default]
    Unknown,
    /// サンプル数。0 = 続かない。
    Frames(u32),
    /// 終わらない。
    Endless,
}

/// `ExportWav` の用途。WAV の隣に書く sidecar と、範囲の後の余韻を描くかが決まる。
///
/// sidecar は動画側が live の shmem 平面を読めないぶんを焼いたもの: `.modenv` = 変調エンベロープ
/// ([`crate::mod_sidecar::ModEnvSidecar`])、`.launcher` = ランチャーの走行状態の遷移列 (r.md #87、
/// [`crate::launcher_sidecar::LauncherSidecar`])、`.vis` = 可視化 device が映す音 ([`crate::vis_sidecar::VisSidecar`])、
/// `.live` = 画面のメーターなどの表示値 ([`crate::live_sidecar`])。
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub enum WavExportKind {
    /// 単体の WAV / bounce (sidecar の読み手が居ない)。
    Audio,
    /// 動画書き出しの音声。
    Video {
        /// daw_gui がプラグインのエディタの絵を撮りながら少しずつ進めさせる
        /// ([`crate::audio_bridge::ProjectTelemetry::export_limit`])。
        paced: bool,
        /// DAW の画面ごとの書き出しなら、動く図のもとを `.live` に録る device。
        screen: Option<ScreenDevices>,
    },
    /// 動画書き出しの範囲の**直前**。可視化に渡す音を録るだけなので、余韻は描かない。
    VideoLead,
}

/// 画面ごとの書き出しで、動く図が映りうる device の id。
#[derive(Debug, Clone, Default, PartialEq, Eq, Encode, Decode)]
pub struct ScreenDevices {
    /// スペクトラムを出す内蔵 device (通った音を録る)。
    pub spectra: Vec<u64>,
    /// 内蔵シンセ FM4 (鳴っている中身を録る、[`crate::fm4_view::Fm4ViewRecorder`])。
    pub fm4: Vec<u64>,
}

impl WavExportKind {
    #[must_use]
    pub fn writes_sidecars(&self) -> bool {
        *self != Self::Audio
    }

    #[must_use]
    pub fn renders_tail(&self) -> bool {
        *self != Self::VideoLead
    }
}

/// 1 回の描画でどの処理段を通すか。engine の compile が program の形に焼く (通さない device は op を
/// 出さない / 通さない段は program に「掛けない」と書く) ので、描く関数 (`render_master_buffer`) は
/// scope に依らず 1 本 (アーキ不変条件 6)。**Song を書き換えて処理を消さない** — どのトラックを描くかは
/// 送り手が Song で決め、どの段を通すかはここで決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Encode, Decode)]
pub enum RenderScope {
    /// 曲そのまま (トラックの device → フェーダー → master の fx / 音量 / Limiter)。live / 書き出し /
    /// ラウドネス解析。
    #[default]
    Mix,
    /// トラックの PostFx 点まで: device チェーン (内蔵 device / Parallel の混ぜを含む) を通し、フェーダー
    /// (volume / pan / mute / solo) と master を通さない。Bounce (with FX) — 焼いた音は新しいトラックに置き、
    /// フェーダーとそこから先 (send / 親 group) は元トラックから写す (`Song::place_bounce_with_fx`) ので、
    /// 焼く側で通すと写したフェーダーでもう一度掛かる。
    PostFx,
    /// 素材の音だけ (pre-FX): クリップの音と音源 (音声入力を持たない device) の出力。音声入力を持つ
    /// device / 内蔵 device / Parallel の分割と混ぜ (chain の gain / pan / mute / solo・出力 trim・
    /// gain match) / フェーダー / master を通さない。Bounce In Place / Glue — 焼いた音は元のトラックへ
    /// 戻り、再生時にこれらの段をもう一度通るので、焼く側で通すと二重に掛かる。
    ///
    /// `through_instrument`: 音声入力も持つ楽器 (`PluginInstance::hybrid_instrument`) が主役のトラックで、
    /// チェーンの頭からその楽器までを再生と同じに全部通す (後ろは上の規則のまま)。焼いた音は楽器の直後から
    /// 流す (`AudioEvent::after_instrument`) ので、楽器までの段は二重に掛からない。決めるのは
    /// `common::model::BakeRoute`。
    Sources { through_instrument: bool },
}

impl RenderScope {
    /// 音声入力を持つ device と内蔵 device を通すか。`through_instrument` の楽器までの区間はこの答えの外
    /// (`common::model::scoped_devices` が device ごとの scope を返す)。
    #[must_use]
    pub fn track_fx(self) -> bool {
        !matches!(self, Self::Sources { .. })
    }

    /// トラックのフェーダー (volume / pan / mute / solo) を掛けるか。
    #[must_use]
    pub fn fader(self) -> bool {
        matches!(self, Self::Mix)
    }

    /// master の fx chain / 音量 / Limiter を通すか。
    #[must_use]
    pub fn master(self) -> bool {
        matches!(self, Self::Mix)
    }
}

// =====================================================================
// 共有 struct (両 channel から参照される payload)
// =====================================================================

/// Data-plane session parameters, sent to both children right after the
/// handshake. shmem 名と audio format の SSoT。
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub struct AudioSession {
    /// `AudioBridge` (playhead / peaks / mod scalars / preroll mirror) の
    /// shmem os_id。
    pub shmem_id: String,
    /// resource monitor の `MetricsBridge` shmem os_id
    /// (`metrics_bridge::metrics_shmem_id(pid)`)。 daw_audio / daw_plugin_host
    /// がこれで `MetricsBridgeHandle::open` し、 DSP load / per-plugin CPU を publish。
    pub metrics_shmem_id: String,
    /// r.md #50: マスター出力サンプルリング (`scope_bridge::scope_shmem_id(pid)`)
    /// の shmem os_id。daw_audio がこれで `ScopeBridgeHandle::open` し、
    /// `render_master_buffer` の出力を毎バッファ書き込む。daw_plugin_host は使わない。
    pub scope_shmem_id: String,
    /// r.md #129: device 単位のサンプルリング (`device_scope_bridge::device_scope_shmem_id(pid)`)
    /// の shmem os_id。daw_audio がこれで `DeviceScopeBridgeHandle::open` し、scope 対象の EQ の
    /// 出力を書き込む。daw_plugin_host は使わない。
    pub device_scope_shmem_id: String,
    /// 鳴っている FM4 の中身を画面へ返す面 (`fm4_view::fm4_view_shmem_id(pid)`) の shmem os_id。daw_plugin_host が
    /// 開いて書き、daw_audio は画面ごとの書き出しの間だけ読む。
    pub fm4_view_shmem_id: String,
    pub sample_rate: u32,
    pub max_frames: u32,
    pub channels: u16,
    /// 出力デバイスへ無音を出す (描画・メーター・scope のリングは通常どおり動く)。窓の無い検証用の起動
    /// (`daw_gui --script`、`--gui` なし) が立てる — テストが再生しても実機のスピーカーが鳴らない。
    /// daw_plugin_host は使わない。
    pub mute_output: bool,
}

/// Phase 2 (`docs/plan_automation.md` §7.5): 1 parameter のメタデータ。
/// CLAP `clap_param_info` / VST3 `ParameterInfo` の host 側
/// representation。 `id` の解釈は plugin format ごと:
/// - CLAP: `clap_param_info.id` (`clap_id` = `u32`)
/// - VST3: `Steinberg::Vst::ParamID` = `uint32`
///
/// `min_value` / `max_value` / `default_value` は plain 単位 (= plugin
/// の native スケール)。 VST3 は IEditController が normalized 0..=1 で
/// 扱うため、 plugin_host 側で plain 変換を済ませて送る。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct PluginParamInfo {
    pub id: u32,
    pub name: String,
    pub module: String,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
    pub flags: u32,
}

/// r.md #138: 音源プラグインが申告する鍵盤 1 つの名前 (例 `36` → `"Kick"`)。
/// CLAP `clap.note-name` / VST3 `IUnitInfo::getProgramPitchName` の host 側表現。
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub struct KeyName {
    /// MIDI key (0..=127)。
    pub key: u8,
    pub name: String,
}

/// `PluginParamInfo.flags` のビット定数。 CLAP `clap_param_info_flags`
/// と 1:1 対応 (VST3 backend も同 bitset に正規化して送る)。
pub mod plugin_param_flags {
    pub const STEPPED: u32 = 1 << 0;
    pub const PERIODIC: u32 = 1 << 1;
    pub const READONLY: u32 = 1 << 2;
    pub const HIDDEN: u32 = 1 << 3;
    pub const AUTOMATABLE: u32 = 1 << 4;
    pub const MODULATABLE: u32 = 1 << 5;
    pub const REQUIRES_PROCESS: u32 = 1 << 6;
    /// r.md #117: CLAP `CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID` (ノート単位の `param_mod`)。
    /// VST3 は立てない。
    pub const MODULATABLE_PER_NOTE_ID: u32 = 1 << 7;
}

/// Single entry in the `AllPluginStates` reply.
///
/// `data` is the plugin's serialized state (= bytes blob), `None` if:
/// - plugin doesn't implement the state extension (= state save unsupported)
/// - state save returned `Ok(None)` (= plugin opted out)
/// - `error` is `Some(...)` (= state save failed)。一部だけ取れたとき (LV2 のポートの値) は両方入る
///
/// `error` is set when `state_save()` returned `Err(...)`. daw_gui surfaces
/// the aggregated error list in `status_message` so the user notices that
/// their saved project will reload with default plugin state for the
/// affected device(s) (= silent corruption fix). `None` = save succeeded.
///
/// `project` は外側 ([`PluginEvent::AllPluginStates`]) が持つので、ここは Song 内の
/// `device_id` だけ。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Encode, Decode)]
pub struct SlotState {
    /// 安定 device id (`PluginInstance::id`)。
    pub device_id: u64,
    /// どの音の設定か (`PluginInstance::sound_id`)。曲の番号と違えば、別の音の物。
    pub sound: u64,
    pub data: Option<Vec<u8>>,
    /// VST3 の画面側だけの設定 (`PluginInstance::controller_state`)。空 = 無くなった。`None` = 取れなかった (理由は host の
    /// ログ) か、画面側が別になっていない plugin で、前に保存した物を残す。
    pub controller_state: Option<Vec<u8>>,
    /// `PluginInstance::param_keys`。空 = 控える物が無い。
    pub param_keys: Vec<ParamKey>,
    /// (r.md #5 ARA2) ARA document archive for this device, if it is an ARA
    /// plug-in with a live session. Collected alongside `data` on project save
    /// and stored into `PluginInstance.ara_archive` (its table of contents into
    /// `PluginInstance.ara_archive_ids`).
    pub ara_archive: Option<AraArchive>,
    pub error: Option<String>,
    /// `process()` から戻らないので、聞いていない (`error` も入る)。
    pub unanswered: bool,
    /// r.md #160: この device のエディタ窓へ届いた最後のユーザーの入力の印 (`0` = 届いていない。前に受け取った
    /// 値と違えば、その間に窓を触った)。daw_gui は閉じるときの state の比較を、これが変わった device に絞る。
    pub editor_touch: u64,
    pub window_edits: WindowEdits,
}

/// plugin が処理を待たせていた窓での編集が、この応答の state に入ったか。処理の来ていない plugin (バイパス中など) の分は、
/// 応答を集める直前に host が受け取らせる。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Encode, Decode)]
pub enum WindowEdits {
    /// 言うことは無い (編集は普段どおり [`PluginEvent::PluginStateChanged`] で報告した)。
    #[default]
    Reported,
    /// いま受け取らせたので入っている。`PluginStateChanged` は送っていない。
    Taken,
    /// 受け取らせられなかったので、入っていない。
    Left,
}

/// plug-in host が書いた ARA アーカイブと、その **目次** (中にある audio source / audio modification の persistent id)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Encode, Decode)]
pub struct AraArchive {
    pub bytes: Vec<u8>,
    pub ids: Vec<String>,
}

/// Timeline placement + stretch of one ARA playback region, in seconds. Shared
/// by [`AraClipSpec`] (the full clip spec, used to build a document) and
/// [`AraRegionUpdate`] (a lightweight property update matched by id). The
/// *modification* range is the audible source slice — fixed, since the source
/// audio never changes; the *playback* range is where that slice sits on the
/// song timeline. When `time_stretch` is set the plug-in maps the modification
/// slice onto a different playback duration (pitch-preserving), otherwise the
/// two durations are kept equal (Raw — no transformation).
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub struct AraRegionPlacement {
    pub start_in_playback_seconds: f64,
    pub duration_in_playback_seconds: f64,
    pub start_in_modification_seconds: f64,
    pub duration_in_modification_seconds: f64,
    /// Enable `kARAPlaybackTransformationTimestretch` on the region. `false` =
    /// playback duration equals modification duration (Raw / no stretch).
    pub time_stretch: bool,
}

/// One playback region exposed to an ARA plug-in: the clip window's piece of one
/// audio event, with the audio source and audio modification it plays. The host
/// (daw_gui) resolves a track's audio clips into these before sending
/// `SetupAraDocument`. 名前はすべて安定 id から作る (`crate::ara_ids`)。
///
/// v29: source は常に絶対 WAV path。旧 `AraSourceSpec::Pcm` (in-memory f32 を
/// wire に直載せ — 3 分 stereo で ~69MB と 16MB wire 上限を必ず超える) は
/// 廃止し、bounce 済み in-memory audio は GUI が project cache へ WAV として
/// materialize してから path を渡す (`docs/plan_arch_refactor.md` §2)。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AraClipSpec {
    /// Decode this absolute WAV path inside the plugin host (on demand).
    pub source_wav: std::path::PathBuf,
    /// ARA audio source の persistent id (素材ごとに 1 つ、`ara_ids::source_id`)。
    pub source_id: String,
    /// ARA audio modification の persistent id (content と take ごとに 1 つ、`ara_ids::modification_id`)。
    /// 同じ id の region は 1 つの modification を共有する (分割の片は Melodyne の編集を共有する)。
    pub modification_id: String,
    /// modification を document に新しく作るとき、編集を写して始める元の候補 (近い順、event の
    /// `AudioEvent::take_origins`)。 自分の状態がどこにも無いときに使う (`daw_plugin_host::ara::graph_plan`)。
    pub modification_origins: Vec<AraModificationOrigin>,
    /// playback region のキー (`ara_ids::region_key`、永続しない)。
    pub region_key: String,
    pub placement: AraRegionPlacement,
}

/// 写して始める元の modification 1 つ ([`AraClipSpec::modification_origins`])。
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub struct AraModificationOrigin {
    /// 元の take が居るプロジェクトの engine slot。 開いていなければ `None` (クリップボードの写しからだけ引ける)。
    pub project: Option<ProjectKey>,
    /// 元の take が居たプロジェクトの `Song::project_id` (クリップボードの写し
    /// [`PluginCommand::SnapshotAraClipboard`] を引く鍵)。
    pub project_id: u64,
    /// 元の modification の persistent id (元のプロジェクトの id の空間、`ara_ids::origin_modification_id`)。
    pub modification_id: String,
}

/// A lightweight update of an existing ARA playback region's placement, matched
/// to its region by `region_key`. Sent via `UpdateAraRegions` when only the
/// timeline placement / stretch of already-present clips changed (manual
/// edge-drag, tempo change, clip move) so the plug-in can
/// `updatePlaybackRegionProperties` in place instead of rebuilding the whole
/// document (which would interrupt playback).
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AraRegionUpdate {
    pub region_key: String,
    pub placement: AraRegionPlacement,
}

// =====================================================================
// gui → daw_audio
// =====================================================================

/// Commands from daw_gui to the audio engine. `LoadSong` is the
/// dominant size variant, but the `Song` wire form is blob-less by
/// construction (see module doc) so boxing per-variant is unnecessary.
///
/// **`project` を持つ variant はその project (= タブ) の engine slot に効く**
/// (`docs/plan_project_tabs.md` §3)。持たない variant はデバイス全体
/// (Panic / park / worker pool / Global Sampler の試聴 / 終了)。
/// worker pool 1 世代分の仕様 (`AudioCommand::OpenWorkerPool` / `PluginCommand::OpenWorkerPool` の payload)。
///
/// plugin-host worker は `n_pairs` 本で、audio 側の依頼口と `worker_bridge_shmem_id` の `channels[i]` と named event の
/// 対 (`wake_event_names[i]` / `done_event_names[i]`) で組む。audio 側で plugin を依頼する runner (callback スレッド +
/// audio worker) は `n_runners` 本で、pair を 1 本ずつ借りる。残りの pair は予備 — timeout した依頼の中に host の
/// worker が居る pair を借りていた runner が借り替える (`daw_audio` の `WorkerRig`)。event 名も依頼番号も世代
/// (`generation`、daw_gui が pool を作り直すたびに進める) 込みなので、旧世代の依頼や signal が新しい pool に漏れない
/// (`plugin_ref` の poisoning contract / `worker_bridge` の module doc)。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct WorkerPoolSpec {
    pub n_pairs: u32,
    pub n_runners: u32,
    pub generation: u32,
    pub worker_bridge_shmem_id: String,
    pub wake_event_names: Vec<String>,
    pub done_event_names: Vec<String>,
}

impl WorkerPoolSpec {
    /// 受け取った側が `channels[i]` / event 名を数で引く前の検証 (IPC 由来の数を信じない)。
    pub fn validate(&self) -> anyhow::Result<()> {
        let n = self.n_pairs as usize;
        anyhow::ensure!(
            self.wake_event_names.len() == n && self.done_event_names.len() == n,
            "worker pool: {} wake / {} done event names for {n} pairs",
            self.wake_event_names.len(),
            self.done_event_names.len()
        );
        anyhow::ensure!(n <= crate::worker_bridge::MAX_WORKERS, "n_pairs {n} exceeds MAX_WORKERS");
        anyhow::ensure!(
            (1..=self.n_pairs).contains(&self.n_runners),
            "n_runners {} must be within 1..={n}",
            self.n_runners
        );
        Ok(())
    }
}

/// 行の主導権をアレンジへ返す拍 ([`AudioCommand::SwitchRowToArranger`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq, bincode::Encode, bincode::Decode)]
pub enum ArrangerReturn {
    /// 次のグローバル量子化の境界 (停止中はその場)。
    Quantized,
    /// 量子化を待たず今すぐ。
    Now,
}

/// セルの押し方 ([`AudioCommand::LaunchCell`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum CellPress {
    /// 押した: 鳴らす。
    Fire,
    /// 鳴っている Toggle のセルをもう一度押した: 止める。「鳴っている」かは GUI だけが決める — engine も自分の状態で決めると、
    /// 再生の始まりぎわのように見えている時点がずれた所で、`Song` に残した主導権と音が食い違う。
    Stop,
    /// 離した。
    Release,
}

/// トラックの行をアレンジへ録るか ([`AudioCommand::SetRowRecording`])。録っている間、行はフォローアクションでは動かない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, bincode::Encode, bincode::Decode)]
pub enum RowRecording {
    /// 録る。録音が始まる所 (もう始まっていれば今) で、量子化を待たずアレンジへ返す。始まらなければ返さない。
    Return,
    /// 録るが、アレンジへは返さない (録音の始まりを待つ間に、その行のセルを撃った)。
    Stay,
    /// 録らない。`Song` に書かれる前に engine だけが返していたら、`Song` の供給元へ戻す。
    Off,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum AudioCommand {
    /// Handshake reply to `AudioEvent::Hello`.
    Ack,
    Session(AudioSession),
    /// プロジェクト (= タブ) の engine slot を作る。`LoadSong` より前に必ず 1 回。
    /// engine は off-thread で per-project の RT 状態 (scratch / launcher / mod tick /
    /// bus) を構築し、telemetry (`AudioBridge`) の空き slot を `project` で claim する。
    /// `MAX_PROJECTS` を超えたら無視 (GUI 側が先に cap を守る)。
    OpenProject { project: ProjectKey },
    /// プロジェクトの engine slot を捨てる (タブを閉じた)。RT から外し off-thread で
    /// drop、telemetry slot を解放する。以後この `project` 宛の command は捨てられる。
    CloseProject { project: ProjectKey },
    /// `ScopeBridge` (マスターメーター / ラウドネス) と Global Sampler の `Master`
    /// ソースが書く master をこの project にする (= アクティブなタブ)。
    /// タブ切替で daw_gui が送る。
    SetScopeProject { project: ProjectKey },
    /// 再生を始める。`preroll_samples > 0` なら、その長さだけ count-in を数えてから曲に入る (count-in の間は曲を描かず
    /// クリックだけを鳴らす)。count-in の持ち主は再生で、曲に入るか [`Stop`](Self::Stop) か
    /// [`CancelCountIn`](Self::CancelCountIn) で終わる。もう走っていれば何もしない。
    Play { project: ProjectKey, preroll_samples: u64 },
    /// 数えている count-in を打ち切り、すぐ曲に入る。数えていなければ何もしない。
    CancelCountIn { project: ProjectKey },
    /// r.md #118: 停止した位置から続ける再生 (Shift+Space)。 `Play` と違いランチャーのセルを
    /// 撃ち直さず、 止まったときの位相のまま鳴らす。
    PlayContinue { project: ProjectKey },
    Stop { project: ProjectKey },
    /// ここから [`EndAtomic`](Self::EndAtomic) までの transport 要求 (`SeekTo` / `Play` 系) と
    /// ランチャーの操作を、engine の **同じ buffer で** 効かせる。
    ///
    /// 別々の message のままだと、間にオーディオの 1 buffer が挟まることがある — 「seek して、
    /// その位置からセルを鳴らす」が割れると、セルがアレンジより 1 buffer 遅れたまま回り続け、
    /// 停止中からセルを撃つと再生開始に乗り遅れて次の量子化境界まで鳴らない。engine の受信側は
    /// 括りの中身を溜め、`EndAtomic` で audio thread へ 1 件として渡す
    /// (daw_audio の `engine::BatchGate`)。
    ///
    /// **まとめるのは `SeekTo` / `Play` / `PlayContinue` / `CancelCountIn` / `Stop` とランチャーの操作だけ。**
    /// それ以外 (`LoadSong` / `StartRecording` / `SetLoop` 等) は括りの中でも届いた時点で処理される。
    /// 括りは必ず閉じること — 開いている間、上の要求は engine に効かない。入れ子にはできない。
    /// 1 つの括りに載るランチャーの操作には上限があり (daw_audio の `ATOMIC_BATCH_LAUNCHES`)、
    /// 超えた分は順序を保ったまま次の buffer へ回りうる。
    BeginAtomic { project: ProjectKey },
    /// [`BeginAtomic`](Self::BeginAtomic) の括りを閉じる。
    EndAtomic { project: ProjectKey },
    /// パニックボタン — master 出力を declick フェードで一瞬ミュート
    /// する。 panic は直後に（master がミュートされてから）plugin_host へ
    /// `ReinitAllPlugins` が送られるので、 全 plugin を mix から外す瞬間の
    /// 段差クリックがフェードで隠れる。 audio engine は master を fade-out
    /// して **`PanicRelease` が来るまで 0 で hold** する（plugin-host hang
    /// 用に数秒の安全 auto-release あり）。transport の Stop とは独立。
    /// デバイス全体 (全 project の合算出力) に掛かる。
    Panic,
    /// パニックの declick hold を解除して fade-in に移す。 daw_gui が
    /// `PluginEvent::PluginsReinitDone` を受けてから送る。
    PanicRelease,
    /// 全量 Song snapshot の再送 (編集 → frame 末 flush の 1 経路のみ)。
    /// wire 形は blob-less (`PluginInstance` の手書き Encode)。
    LoadSong { project: ProjectKey, song: crate::model::Song },
    /// 再生ループの状態を丸ごと更新する (ON/OFF と範囲は 1 つの値 =
    /// [`crate::model::LoopRegion`] で、 別コマンドに割らない)。 ループは `Song` に
    /// 属さない session state なので `LoadSong` では届かず、 この経路だけが engine の
    /// ループ状態を書き換える。
    SetLoop { project: ProjectKey, region: crate::model::LoopRegion },
    SetMasterGain { project: ProjectKey, gain: f32 },
    /// プラグインが報告した自身の processing latency (samples)。 PDC の入力。
    ///
    /// これは **ユーザーが作った中身ではなく実行時の観測値** なので `Song` には
    /// 載せない (`Song` に持つと保存され、開き直したときに host の報告と食い違って
    /// 「開いただけで `*`」 になる — r.md #9)。 真実源は plugin host で、
    /// daw_gui は `PluginEvent::PluginLatencyChanged` をそのまま中継するだけ。
    ///
    /// 宛先は安定 `device_id` (アーキ不変条件 1)。 track 合計は engine 側が
    /// `compile_schedule` で chain から導出するので、 GUI は集計しない。
    /// device が消えたときは `samples = 0` / `from_song = false` を送って entry を畳む。
    ///
    /// `from_song` = 届く音やノートではなく、曲の位置から自分で音を作る (VOICEVOX / ARA)。
    SetDeviceLatency { project: ProjectKey, device_id: u64, samples: u32, from_song: bool },
    /// プラグインが答えた響きの長さ ([`Self::SetDeviceLatency`] と同じく実行時の観測値)。書き出しと焼き込みが、曲の後を
    /// いつまで描くかに使う。device が消えたら `Unknown` を送って entry を畳む。
    SetDeviceTail { project: ProjectKey, device_id: u64, tail: TailLength },
    /// r.md #131: **host への読み込みがまだ確定しておらず、確定までトラックを止める device** の全集合 (置き換え、
    /// 空 = 無し)。
    ///
    /// engine はこれを compile の入力にし、この device を持つトラック (と group の子孫) をグラフに入れない
    /// (`Song::executable_mask`) — 有効に戻した / 開いた直後のトラックが、登録の無い device を素通しにした
    /// 「FX の掛かっていない音」を鳴らさず、読み込みが確定した瞬間から鳴る。鳴っているトラックへ置いた device は
    /// 載せない (トラックは置く前の音のまま鳴り、登録が届くまでその device は素通し。どちらにするかは daw_gui の
    /// `PendingLoad::holds_track`)。読み込みに失敗した device は集合から外れるので従来どおり素通しになる。
    ///
    /// これも `Song` に載らない実行時の状態。所有者は daw_gui の `pending_plugin_loads` で、engine は写しを持つだけ
    /// (project が切り替わっても engine からは捨てない — GUI は新しい曲の集合を `LoadSong` の前に送ってくる)。
    /// 順序は GUI が守る: 増える分は構造 (`LoadSong`) より前、減る分は `OpenPluginShmem` / `LoadSong` より後。
    SetLoadingDevices { project: ProjectKey, device_ids: Vec<u64> },
    /// Offline-render the song to a WAV file. daw_audio freewheels through
    /// the song using its existing AudioWorker pool + plugin handshake, then
    /// replies with `AudioEvent::ExportWavComplete`.
    ///
    /// `range` (r.md #54 で **拍** へ統一):
    /// - `None` — full-song export (frame 0 → `timing::song_end_beat` + tail).
    /// - `Some((start_beat, end_beat))` — render only that window
    ///   (cold start at `start_beat`; matches pressing Play there).
    ///
    /// 拍→サンプル換算は **daw_audio 側だけ**が行う (`beats_to_samples` =
    /// tempo automation を積分する SSoT)。GUI 側で定数 BPM 換算してフレームを
    /// 送っていた旧形は、テンポカーブのある曲で engine の走査位置と範囲の端が
    /// ずれるため撤去した。
    ///
    /// オフライン描画はエンジン全体で同時に 1 本 (`export_running` 予約)。描画中は
    /// **全 project の live 出力が無音**になり、他のタブの再生位置もその間だけ止まる。
    ExportWav {
        project: ProjectKey,
        path: std::path::PathBuf,
        range: Option<(f64, f64)>,
        kind: WavExportKind,
    },
    /// (r.md #54) 範囲のラウドネスをオフラインで解析する。`ExportWav` と
    /// **同じ freewheel 経路** (`render_master_buffer` → 出力先だけ差し替え) を
    /// 通るので、解析値は同じ範囲を書き出した WAV の値と一致する。
    ///
    /// `range` は拍。`None` = 全曲。減衰 tail は測らない (範囲ちょうど)。
    /// 途中経過は [`AudioEvent::LoudnessAnalysisProgress`]、確定は
    /// [`AudioEvent::LoudnessAnalysisComplete`]。中断は `CancelExport` と共通。
    AnalyzeLoudness { project: ProjectKey, range: Option<(f64, f64)> },
    /// Abort the in-flight offline render, whichever project it belongs to
    /// (= `ExportWav` / `AnalyzeLoudness` / `BounceClipFxOnline`).
    /// No-op when no offline render is running.
    CancelExport,
    /// Offline-render a range of the **currently loaded song** to a WAV file
    /// (`Bounce`, `docs/plan_audio_clip.md` §3.8 / `J` Glue の焼き込み、
    /// `docs/plan_glue_bake.md`)。 送り手が先に `LoadSong` で対象トラックだけを
    /// 残した song を積み、どの処理段を通すかは `scope` が決める (Bounce with FX =
    /// `PostFx`、Bounce In Place / Glue = `Sources`)。 Replies with `AudioEvent::BounceClipFxComplete`。
    /// 範囲は拍 (`ExportWav` と同じく換算は engine 側 SSoT)。
    ///
    /// `warm` = 曲頭から走査するか。 plugin chain を通す bounce は tail /
    /// sidechain / パラメータランプが `start_beat` 時点で積み上がっている必要が
    /// あるので `true`。 楽器を通さず素材だけを焼く Glue は「その位置で再生を
    /// 押した音」が欲しいので `false` (= 範囲頭から cold で走る。 曲頭からの空走査を
    /// トラック数ぶん繰り返さない)。
    BounceClipFxOnline {
        project: ProjectKey,
        path: std::path::PathBuf,
        source_track: u32,
        source_clip: u32,
        start_beat: f64,
        end_beat: f64,
        warm: bool,
        scope: RenderScope,
        /// `Some(番号)` = 音源に残っている音 (押さえたままのノート / 余韻) を焼かない: live を止めてから
        /// [`AudioEvent::BakeAwaitsPlugins`] を返し、[`Self::BakePluginsReady`] が届くまで描き始めない。`None` =
        /// 描く plugin が無いのですぐ描く。
        clean_start: Option<u64>,
    },
    /// [`AudioEvent::BakeAwaitsPlugins`] への返事: plugin の用意が済んだ。`request` は echo (違う番号は効かない)。
    BakePluginsReady { project: ProjectKey, request: u64 },
    /// [`AudioEvent::BakeReleasesPlugins`] への返事: plugin が実時間の処理に戻った (か、戻す plugin host が居ない)。
    BakePluginsReleased { request: u64 },
    /// Reposition the audio engine's playhead. `samples` is the absolute
    /// frame offset at the engine sample rate. Takes effect on the next
    /// audio buffer regardless of `playing` state.
    SeekTo { project: ProjectKey, samples: u64 },
    /// Tell the audio engine the project directory so it can
    /// resolve `AudioSourcePath::ProjectRelative` entries.
    SetProjectDir { project: ProjectKey, dir: Option<std::path::PathBuf> },
    /// `track` は stable な `Track::id`。 audio engine 側は
    /// `s.tracks.iter_mut().find(|t| t.id == track)` で look up する。
    /// 値のみの更新 (再 compile 不要、engine が live-read)。
    SetTrackVolume { project: ProjectKey, track: u32, volume: f32 },
    SetTrackPan { project: ProjectKey, track: u32, pan: f32 },
    SetTrackMuted { project: ProjectKey, track: u32, muted: bool },
    SetTrackSolo { project: ProjectKey, track: u32, solo: bool },
    /// r.md #129: 内蔵 device (`Device::Native`) の値 (ON/OFF + パラメーター) を丸ごと差し替える。
    /// 値のみの即時更新で、構造 (配線 / 位置) はフレーム末の `LoadSong` が運ぶ。
    ///
    /// パラメーター 1 個ごとの variant を並べず **値 1 組**を送る: `NativeParams` は数値だけの
    /// `Copy` 型 (200 byte 以下) なので bulk には当たらない (不変条件 2)。`device_id` は song 全体で
    /// 一意なので track を持たない (前例 `SetChainGain`)。種類違いの値は受信側が捨てる。
    SetNativeDevice { project: ProjectKey, device_id: u64, bypassed: bool, params: crate::model::NativeParams },
    /// r.md #129: master のフェーダー後 Limiter の値。先読み遅延の有無は `LoadSong` の compile が焼く。
    SetMasterLimiter { project: ProjectKey, limiter: crate::model::MasterLimiterSettings },
    /// r.md #129: SC Listen する内蔵 device の id (`None` = 解除)。**聴き方の都合**で Song には書かない。
    /// engine は `SetScListen` と `CloseProject` 以外で値を変えない (LoadSong / project 切替でも解除しない)。
    /// Listen を持たない種類 (`NativeKind::accepts_listen`) の id は engine が無視する。
    SetScListen { project: ProjectKey, device_id: Option<u64> },
    /// r.md #157: 再生中にコードトラックを鳴らすトラック (`None` = 鳴らさない) と voicing。**聴き方の都合**で
    /// Song には書かない (`SetScListen` と同じ扱い: 書き出しに入らず、engine は LoadSong / project 切替でも
    /// 解除しない)。鍵盤は engine が Song のコードから off-RT で組む (`daw_audio::chord_audition`)。
    SetChordAudition { project: ProjectKey, track_id: Option<u32>, voicing: crate::model::Voicing },
    /// r.md #151: device (plugin / 内蔵 / Parallel) の Mix (原音との混ぜ具合 `0..=1`) の値のみ更新。
    /// `device_id` は song 全体で一意なので track を持たない。
    SetDeviceMix { project: ProjectKey, device_id: u64, mix: f32 },
    /// r.md #151: Δ (差分試聴) 中の device id の全体 (空 = 解除)。**聴き方の都合**で Song には書かない
    /// (`SetScListen` と同じ扱い: 書き出しに入らず、engine は LoadSong / project 切替でも解除しない)。
    /// [`crate::model::MAX_DELTA_DEVICES`] 個まで (engine も切り詰める)。
    SetDeltaDevices { project: ProjectKey, device_ids: Vec<u64> },
    /// r.md #129: スペクトラムを計算する device (EQ Par が開いているもの) の id。
    /// `MAX_DEVICE_SCOPES` 以下 (engine も切り詰め・重複除去する)。サンプルは shmem で運ぶ。
    SetDeviceScopes { project: ProjectKey, device_ids: Vec<u64> },
    /// Realtime aux-send level update。 `track` = source の `Track::id`、
    /// `send_id` = その track の `sends` 内 stable `Send::id` (v29)。
    /// 値のみの更新 — graph は再 compile されない。
    SetSendGain { project: ProjectKey, track: u32, send_id: u32, gain: f32 },
    /// Realtime per-send mute toggle. Same idiom as `SetSendGain`.
    SetSendEnabled { project: ProjectKey, track: u32, send_id: u32, enabled: bool },
    /// r.md #110 Parallel: chain の gain (linear) の値のみ更新。 `track` = chain を持つ
    /// track (master は `MASTER_TRACK_ID`)、 `chain_id` = 安定 `ParallelChain::id`。
    /// graph は再 compile されない (`SetSendGain` と同じ idiom)。
    SetChainGain { project: ProjectKey, track: u32, chain_id: u64, gain: f32 },
    /// r.md #110 Parallel: chain の pan (`-1..=1`) の値のみ更新。
    SetChainPan { project: ProjectKey, track: u32, chain_id: u64, pan: f32 },
    /// r.md #110 Parallel: chain の mute。 RT は Song snapshot から live-read する。
    SetChainMuted { project: ProjectKey, track: u32, chain_id: u64, muted: bool },
    /// r.md #110 Parallel: chain の solo (同じ Parallel 内の他 chain を黙らせる)。
    SetChainSolo { project: ProjectKey, track: u32, chain_id: u64, solo: bool },
    /// r.md #110 Parallel: 出力 trim (linear) の値のみ更新。 `parallel_id` = 安定 `Parallel::id`。
    SetParallelOutGain { project: ProjectKey, track: u32, parallel_id: u64, gain: f32 },
    /// r.md #110 Parallel: gain match の on / off (RT は Song snapshot から live-read)。
    SetParallelGainMatch { project: ProjectKey, track: u32, parallel_id: u64, on: bool },
    /// r.md #112 Parallel: 帯域分割のクロスオーバー周波数 (Hz) の値のみ更新。 順序 (`low <= high`)
    /// と値域は `Parallel::set_split_freq` が両プロセスで同じ規則を通す。 分割モードの切替
    /// (`Split` の variant) は構造変更なので `LoadSong` で運ぶ。
    SetParallelSplitFreq {
        project: ProjectKey,
        track: u32,
        parallel_id: u64,
        edge: crate::model::SplitEdge,
        hz: f32,
    },
    /// r.md #114 Parallel Selector: アクティブ chain (安定 `ParallelChain::id`) の値のみ更新。 RT は
    /// Song snapshot から live-read し、 クロスフェードで切り替える。 規則は
    /// `Parallel::set_active_chain` が両プロセスで同じ。
    SetParallelActiveChain { project: ProjectKey, track: u32, parallel_id: u64, chain_id: u64 },
    /// r.md #114 Parallel Selector: クロスフェード時間 (ms、 値域 `SELECTOR_FADE_RANGE`) の値のみ更新。
    SetParallelSelectorFade { project: ProjectKey, track: u32, parallel_id: u64, fade_ms: f32 },
    /// Record-arm 状態。 audio thread は track.armed を Song に反映するのみ。
    SetTrackArmed { project: ProjectKey, track: u32, armed: bool },
    /// BPM 軽量更新 (transport scrub 中に毎 frame 流れうる)。値のみ。
    SetSongBpm { project: ProjectKey, bpm: f32 },
    /// TimeSig 分子の軽量更新。 1..=32 で clamp 想定。
    SetSongTimeSigNumerator { project: ProjectKey, num: u8 },
    /// r.md #130: 移調の基準値 (`Song::transpose`、半音) の軽量更新。値のみ (BPM と同じく transport の
    /// scrub 中に毎 frame 流れうる)。受け側で ±`TRANSPOSE_MAX_SEMITONES` に丸める。
    SetSongTranspose { project: ProjectKey, semitones: i8 },
    /// GUI が現在 recording 中の lane (track + target) を audio thread に
    /// 通知する。 該当 lane の curve eval を bypass する。 空 Vec = なし。
    SetRecordingLanes {
        project: ProjectKey,
        lanes: Vec<(u32, crate::model::AutomationTarget)>,
    },
    /// メトロノーム on/off。 session-only state (project ごと)。
    SetMetronomeEnabled { project: ProjectKey, enabled: bool },
    /// r.md #49: daw_01 の窓 (メイン / 動画プレビュー / プラグインエディタ) のいずれかが
    /// アクティブか。daw_gui が唯一の判定者で、**事実だけ**を運ぶ。
    ///
    /// engine を park するかどうかは engine 側が決める (再生中 / count-in / 書き出し中 /
    /// 出力が無音か、を engine だけが知っているため)。GUI は「窓がアクティブか」という
    /// 事実だけを運ぶ。
    SetAppActive(bool),
    /// 出力の先読み (各トラックを先のブロックまで描き溜める) をするか。環境設定 (PC ごと) の値で、daw_gui が起動時・
    /// daw_audio の再起動後・設定を変えたときに送る。再生中でもすぐ効く。
    SetRenderAhead(bool),
    /// r.md #156: **開くオーディオデバイス**。handshake の一部で、`Ack` の直後・`Session` の前に必ず 1 回だけ送る。
    /// daw_audio はこれでデバイスを開き (開けなければ OS 標準の既定デバイスへ戻し)、[`AudioEvent::DeviceInfo`] を
    /// 返す。親はその `sample_rate` を `AudioSession::sample_rate` にする (engine はデバイスのレートで動く)。
    ///
    /// **動いている daw_audio のデバイスは替えない** — 設定を変えたら daw_gui が daw_audio を再起動し、新しい
    /// プロセスにこれを送る (`docs/plan_audio_io.md`「切り替え」)。設定の所有者は daw_gui (`app_config.json`)。
    ///
    /// `real_devices` = 実物のデバイスを開いてよいか。`false` (ユーザーの DAW と並んで走る検証用の起動) なら、OS 標準の
    /// 既定も、開けないときに戻る先も、音の出ない合成デバイスにする。
    OpenDevice { config: crate::audio_device::AudioDeviceConfig, real_devices: bool },
    /// r.md #156: この PC のオーディオデバイスを列挙する。返事は [`AudioEvent::AudioDevices`]。
    ListAudioDevices,
    /// 鍵盤レーン click のピッチプレビュー単発 note-on。 `track_id` は
    /// stable `Track::id`。 transport 状態に関係なく発音する。
    PreviewNoteOn {
        project: ProjectKey,
        track_id: u32,
        pitch: u8,
        velocity: u8,
    },
    /// 鍵盤プレビューの note-off。
    PreviewNoteOff { project: ProjectKey, track_id: u32, pitch: u8 },
    /// r.md #51: 録音セッションの開始。 engine はこれを受けて
    /// 1. 曲末の auto-stop を抑止する (録音は曲の後ろへ継ぎ足せる)、
    /// 2. `recording_live` (= 録音要求 && 再生中 && count-in 完了) を publish する。
    ///
    /// count-in は運ばない (`Play` が持つ)。停止中から録るときは、`Play` より先に送る。
    StartRecording { project: ProjectKey },
    /// r.md #51: 録音セッションの終了 (パンチアウト / 停止 / 取り消し)。auto-stop の抑止と `recording_live` を解除する。
    /// transport も count-in も **止めない** — 停止は `Stop`、count-in の打ち切りは `CancelCountIn` の仕事
    /// (パンチアウトは再生継続)。
    StopRecording { project: ProjectKey },
    /// r.md #156: オーディオ入力の録音の準備。**`StartRecording` より前に送る**。engine は書き先の WAV を作り、
    /// 録音が実際に始まった (`recording_live`) ところから `StopRecording` まで、各トラックの入力 ch を書く。
    /// 終わったら `AudioEvent::AudioTakesFinished` を返す (録音が始まる前に取り消されても返す)。
    StartAudioTakes { project: ProjectKey, request: crate::audio_take::AudioTakeRequest },
    /// セルへの録音の準備 (`docs/plan_session_cell_recording.md`)。[`RecordCell`](Self::RecordCell) より前に送る。終わったら
    /// (始まらずに終わっても) `AudioEvent::CellTakeFinished` を必ず 1 回返す。
    StartCellTake { project: ProjectKey, request: crate::cell_take::CellTakeRequest },
    /// 録音 `take_id` の行に、次の小節の頭から録る予約を置く。もう始まっていれば、始まりから数えて次の小節の区切りで終えて
    /// ループに移る予約。終わりが決まっていれば何もしない。ほかのランチャーの操作と同じく、後から来た操作が前の予約を置き換える。
    RecordCell { project: ProjectKey, take_id: u64 },
    /// 録音 `take_id` が始まっていなければやめる。もう始まっていれば [`RecordCell`](Self::RecordCell) と同じ (GUI の見ている状態は
    /// 少し遅れるので、始まったかは engine が決める)。
    CancelCellTake { project: ProjectKey, take_id: u64 },
    /// 録音 `take_id` を、聞こえている所で今すぐ閉じる (書き出し・タブを閉じる)。
    CutCellTake { project: ProjectKey, take_id: u64 },
    /// Stand up the per-buffer plugin process worker pool ([`WorkerPoolSpec`]、plugin host にも同じものを送る)。
    /// pool はデバイス全体で 1 つ (全 project が共有)。
    OpenWorkerPool(WorkerPoolSpec),
    /// plugin host が居なくなった: worker pool を畳み、その host の plugin の登録 (`OpenPluginShmem`) を全 project から外す。
    /// 残すと、読み直さなかった device の登録が、次の host へ依頼し続ける。
    CloseWorkerPool,
    /// Map a `ProcessData` shmem region into the audio engine. 配置
    /// (track / chain 位置) は Song 側の `PluginInstance::id` から解決する
    /// ので positional 情報は運ばない。`token` は worker dispatch で plugin_host の
    /// instance を名指しする 1 ワード ([`InstanceToken`])。
    OpenPluginShmem {
        project: ProjectKey,
        device_id: u64,
        shmem_id: String,
        token: InstanceToken,
    },
    /// Drop the `ProcessData` mapping for `device_id` after the plugin
    /// instance is being torn down.
    ClosePluginShmem { project: ProjectKey, device_id: u64 },
    /// r.md #87 (クリップランチャー): セルを 1 つ撃つ / 離す。
    ///
    /// 宛先は安定 id — `track_id` = [`Track::id`](crate::model::Track)、
    /// `lane_id` = オートメーションレーン行なら [`AutomationLane::id`](crate::model::AutomationLane)、
    /// **トラック行なら `0`** (レーン行とトラック行を 1 本の「行」で表す唯一の区別)。
    /// `clip_id` は撃つセルの `clip.id` (列 = `scene_id` はセル側が持つので運ばない)。
    ///
    /// 離しとトリガーの続き (Gate / Repeat) は engine が [`LaunchMode`](crate::model::LaunchMode) で解釈する。
    LaunchCell {
        project: ProjectKey,
        track_id: u32,
        lane_id: u32,
        clip_id: u32,
        press: CellPress,
        /// 量子化を待たず今すぐ撃つ (r.md #126: ▶ の Alt+click)。
        immediate: bool,
    },
    /// セルを **セル内の拍 `phase_beats` から** 鳴らす (ピアノロールの `f`)。
    ///
    /// [`LaunchCell`](Self::LaunchCell) と違い **[`LaunchMode`](crate::model::LaunchMode)
    /// を見ない** — 「ここから鳴らせ」に押下 / 離しの対は無く、Toggle で鳴っている
    /// セルを止めたり Gate で握ったりしてはいけない。**Launch の量子化は待たない**
    /// (届いた buffer の先頭で効く。GUI は song の `SeekTo` を同時に送る)。
    /// `phase_beats` はセルの `start_beat` からの拍で、engine がループ長へ折り返す
    /// (ワンショットは末尾で切る)。
    LaunchCellFrom {
        project: ProjectKey,
        track_id: u32,
        lane_id: u32,
        clip_id: u32,
        phase_beats: f64,
    },
    /// ランチャーが**セルを鳴らしている全行**を、それぞれのセル内の拍 `phase_beats`
    /// へ揃える (ピアノロールの `f` = 「全体をカーソルの拍から」)。
    ///
    /// 対象は供給元がセルの行だけ — 停止中 (Stop Clips) の行とアレンジ主導の行は
    /// 触らない (アレンジ側は同時に送る `SeekTo` が動かす)。予約が生きている行は
    /// その予約 (セル / 停止 / アレンジ復帰) を今すぐ発火させ、セルへの予約には位相を載せる。
    /// 折り返しと「量子化を待たない」は [`LaunchCellFrom`](Self::LaunchCellFrom) と同じ。
    RephaseLauncherRows { project: ProjectKey, phase_beats: f64 },
    /// r.md #87: 列 ([`Scene::id`](crate::model::Scene)) をまとめて撃つ / 離す。
    /// その列にセルを持たない行は **停止**する (Q11、空セル = 停止)。
    /// `immediate` = 量子化を待たず今すぐ (r.md #126)。
    LaunchScene { project: ProjectKey, scene_id: u32, pressed: bool, immediate: bool },
    /// r.md #87: 1 行を止める (Stop Clips)。アレンジへは戻さない —
    /// ランチャーが主導権を握ったまま無音になる
    /// ([`RowPlayback::LauncherStopped`](crate::model::RowPlayback))。
    /// `immediate` = 量子化を待たず今すぐ止める (r.md #126: 停止ボタンの Alt+click)。
    StopRow { project: ProjectKey, track_id: u32, lane_id: u32, immediate: bool },
    /// r.md #87: 全行を止める (グローバル Stop Clips)。 `immediate` は [`Self::StopRow`] と同じ。
    StopAllRows { project: ProjectKey, immediate: bool },
    /// r.md #87: 1 行の主導権をアレンジへ返す
    /// ([`RowPlayback::Arranger`](crate::model::RowPlayback))。
    SwitchRowToArranger { project: ProjectKey, track_id: u32, lane_id: u32, when: ArrangerReturn },
    /// トラックの行を、いまの録音でアレンジへ録るかを伝える。録音が終われば、どの行も録っていないことになる。
    SetRowRecording { project: ProjectKey, track_id: u32, recording: RowRecording },
    /// r.md #87: 全行の主導権をアレンジへ返す。
    SwitchAllToArranger { project: ProjectKey },
    /// r.md #161: クリップと列のフォローアクションを全体で効かせるか (Live の Enable Follow Actions Globally)。
    /// **聴き方の都合**で Song には書かない (`SetScListen` と同じ扱い: 書き出しは常に on で走り、engine は
    /// LoadSong / project 切替でも値を変えない)。off の間は発火を見送り、鳴っているセルはそのまま回り続ける
    /// (ループしないセルは最後まで鳴って止まる)。
    /// on に戻すと、発火の格子 (撃った拍からの周期) の次の境界から再開する。slot の既定は on。
    SetFollowActionsEnabled { project: ProjectKey, enabled: bool },
    /// Global Sampler (`docs/plan_global_sampler.md` §3.2): daw_gui が create した
    /// 音声リング (`sampler_ring::sampler_shmem_id`) を open し、次の buffer から
    /// `source` の音を書き続ける。既に開いているリングは置き換える (旧世代は
    /// off-thread で drop)。一時停止はリングのヘッダ flag (command 不要)。
    OpenSamplerRing { shmem_id: String, source: SamplerSource },
    /// Global Sampler の試聴: リングの `[start_frame, end_frame)` (`write_frames`
    /// 座標) を master 出力へ加算する。リングへの書き込みの **後**に足すので
    /// 試聴音は再録されない。範囲がリングから押し出されたら engine が自分で止める。
    SamplerPreview { start_frame: u64, end_frame: u64 },
    SamplerPreviewStop,
    /// ブラウザの試聴 (`docs/plan_browser.md` §5): 音声ファイル `path` を `start_secs` 秒から、元の速さのまま master
    /// 出力へ加算する (Global Sampler には録られない)。前の試聴は止まる。デコードは daw_audio が自分でする (wire に PCM を
    /// 載せない)。`request` は daw_gui が振る番号で、返事 ([`AudioEvent::FilePreviewStarted`] など) にそのまま付く。
    /// `gain` は線形。
    /// `sync` があれば、曲のテンポに伸縮して鳴らす。前に出ているタブの曲を再生中なら、`start_secs` がいちばん近い
    /// 小節の頭に重なるようにずらした所からすぐに鳴らし、曲が止まるまで繰り返す。
    FilePreview { request: u64, path: std::path::PathBuf, start_secs: f64, gain: f32, sync: Option<PreviewSync> },
    FilePreviewStop,
    /// 鳴っている試聴の音量 (線形)。
    SetFilePreviewGain(f32),
    /// MIDI Capture の試聴: `track_id` のインストへノート列を送る。`offset_frames`
    /// は受信時点からのフレーム数。engine は buffer 頭で「この buffer に入る
    /// ノート」を鍵盤で弾いたのと同じ口へ流す (= buffer 精度)。
    PreviewSequence { project: ProjectKey, track_id: u32, notes: Vec<PreviewNote> },
    /// 走行中の `PreviewSequence` を止め、鳴っているノートを消音する。
    PreviewSequenceStop { project: ProjectKey },
    /// (r.md #61) **プロセスを正常終了しろ**。daw_gui の終了シーケンス
    /// (`daw_gui::shutdown`) だけが送る。
    ///
    /// 受け側は receive loop を抜け、CPAL stream を明示的に止めて drop
    /// (= デバイスの解放) してから `main` を return する。
    /// 「終わった」の真実源は **プロセスの exit そのもの**で、返信 event は
    /// 用意しない — 「返事を書けた」と「デバイスを解放し終えた」は別の事実で、
    /// 親が欲しいのは後者だけだから (親は `Child::try_wait` で観測する)。
    ///
    /// 親が crash した場合の pipe EOF 経路も同じ teardown に合流するので、
    /// 「終わり方」の実装は 1 つしかない。
    Shutdown,
}

impl AudioCommand {
    /// この command が効く project (`None` = デバイス全体)。recv loop の配送と、
    /// 「閉じたタブへの遅延 command を捨てる」判定の SSoT。
    #[must_use]
    pub fn project(&self) -> Option<ProjectKey> {
        use AudioCommand::*;
        match self {
            OpenProject { project }
            | CloseProject { project }
            | SetScopeProject { project }
            | Play { project, .. }
            | CancelCountIn { project }
            | BeginAtomic { project }
            | EndAtomic { project }
            | PlayContinue { project }
            | Stop { project }
            | LoadSong { project, .. }
            | SetLoop { project, .. }
            | SetMasterGain { project, .. }
            | SetDeviceLatency { project, .. }
            | SetDeviceTail { project, .. }
            | SetLoadingDevices { project, .. }
            | ExportWav { project, .. }
            | AnalyzeLoudness { project, .. }
            | BounceClipFxOnline { project, .. }
            | BakePluginsReady { project, .. }
            | SeekTo { project, .. }
            | SetProjectDir { project, .. }
            | SetTrackVolume { project, .. }
            | SetTrackPan { project, .. }
            | SetTrackMuted { project, .. }
            | SetTrackSolo { project, .. }
            | SetNativeDevice { project, .. }
            | SetMasterLimiter { project, .. }
            | SetScListen { project, .. }
            | SetChordAudition { project, .. }
            | SetDeviceMix { project, .. }
            | SetDeltaDevices { project, .. }
            | SetDeviceScopes { project, .. }
            | SetSendGain { project, .. }
            | SetSendEnabled { project, .. }
            | SetChainGain { project, .. }
            | SetChainPan { project, .. }
            | SetChainMuted { project, .. }
            | SetChainSolo { project, .. }
            | SetParallelOutGain { project, .. }
            | SetParallelGainMatch { project, .. }
            | SetParallelSplitFreq { project, .. }
            | SetParallelActiveChain { project, .. }
            | SetParallelSelectorFade { project, .. }
            | SetTrackArmed { project, .. }
            | SetSongBpm { project, .. }
            | SetSongTimeSigNumerator { project, .. }
            | SetSongTranspose { project, .. }
            | SetRecordingLanes { project, .. }
            | SetMetronomeEnabled { project, .. }
            | PreviewNoteOn { project, .. }
            | PreviewNoteOff { project, .. }
            | StartRecording { project }
            | StopRecording { project }
            | StartAudioTakes { project, .. }
            | StartCellTake { project, .. }
            | RecordCell { project, .. }
            | CancelCellTake { project, .. }
            | CutCellTake { project, .. }
            | OpenPluginShmem { project, .. }
            | ClosePluginShmem { project, .. }
            | LaunchCell { project, .. }
            | LaunchCellFrom { project, .. }
            | RephaseLauncherRows { project, .. }
            | LaunchScene { project, .. }
            | StopRow { project, .. }
            | StopAllRows { project, .. }
            | SwitchRowToArranger { project, .. }
            | SetRowRecording { project, .. }
            | SwitchAllToArranger { project }
            | SetFollowActionsEnabled { project, .. }
            | PreviewSequence { project, .. }
            | PreviewSequenceStop { project } => Some(*project),
            OpenSamplerRing { source, .. } => source.project(),
            Ack
            | Session(_)
            | Panic
            | PanicRelease
            | CancelExport
            | BakePluginsReleased { .. }
            | SetAppActive(_)
            | SetRenderAhead(_)
            | OpenDevice { .. }
            | ListAudioDevices
            | OpenWorkerPool(_)
            | CloseWorkerPool
            | SamplerPreview { .. }
            | SamplerPreviewStop
            | FilePreview { .. }
            | FilePreviewStop
            | SetFilePreviewGain(_)
            | Shutdown => None,
        }
    }
}

/// ループの試聴を曲に合わせるための、素材と曲のテンポ。
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub struct PreviewSync {
    pub bpm: f64,
    pub song_bpm: f64,
}

/// Global Sampler の録音源 (`docs/plan_global_sampler.md` Q3)。session-only
/// (永続化しない — `Track` は開いているタブの `ProjectKey` に縛られる)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Encode, Decode)]
pub enum SamplerSource {
    /// master fx / master gain 適用後、metronome を重ねる前 (= `ScopeBridge` と同じ点)。
    /// 複数プロジェクト時は [`AudioCommand::SetScopeProject`] の project の master。
    #[default]
    Master,
    /// `project` の任意 track の pre-fx / post-fx / post-fader。
    Track { project: ProjectKey, tap: crate::model::AudioTap },
}

impl SamplerSource {
    /// この録音源が縛られている project (`Master` はアクティブなタブに追従するので `None`)。
    #[must_use]
    pub fn project(&self) -> Option<ProjectKey> {
        match self {
            SamplerSource::Master => None,
            SamplerSource::Track { project, .. } => Some(*project),
        }
    }
}

/// [`AudioCommand::PreviewSequence`] の 1 ノート。
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub struct PreviewNote {
    pub offset_frames: u64,
    pub duration_frames: u64,
    pub pitch: u8,
    pub velocity: u8,
}

// =====================================================================
// daw_audio → gui
// =====================================================================

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum AudioEvent {
    Hello {
        pid: u32,
        /// ビルド世代検証 (module doc 参照)。
        protocol_fingerprint: u64,
    },
    /// r.md #156: **今開いているオーディオデバイス**。[`AudioCommand::OpenDevice`] の返事 (handshake の一部) と、
    /// その後デバイスの状態が変わるたび (ドライバー側の変更で開き直した・レイテンシが変わった) に送る。
    ///
    /// handshake では、親はこの `sample_rate` を `AudioSession::sample_rate` の SSoT にする (デバイスがどれも
    /// 開けなかったときは `sample_rate == 0` — 親は `audio_bridge::DEFAULT_SAMPLE_RATE` で session を作り、
    /// engine は音を出さずに動く)。
    DeviceInfo(Box<crate::audio_device::AudioDeviceInfo>),
    /// r.md #156: [`AudioCommand::ListAudioDevices`] の返事。
    AudioDevices(Box<crate::audio_device::AudioDeviceList>),
    /// r.md #156: ドライバー側の変更 (コントロールパネルでレートを変えた等) で、**今の session のまま続けられなく
    /// なった**。daw_gui は daw_audio を再起動して開き直す (`reason` は人が読む 1 行)。同じレート・同じ ch の
    /// ままで済む変更 (バッファサイズ・レイテンシ) は daw_audio が自分で開き直し、[`Self::DeviceInfo`] だけ送る。
    DeviceRestartRequired { reason: String },
    /// IPC pipe が切断された (= 子 exit / panic / decode 失敗 / **writer
    /// task 死**)。 daw_gui 内部の pipe loop が合成する synthetic event。
    /// 受信で該当 child を re-spawn し Session / worker pool / LoadSong /
    /// plugin slots を再構築する。
    ChildDisconnected,
    /// Offline WAV export finished, was cancelled, or failed.
    ExportWavComplete {
        project: ProjectKey,
        error: Option<String>,
        cancelled: bool,
    },
    /// Offline WAV render progress (throttled by sender).
    ExportWavProgress { project: ProjectKey, done: u64, total: u64 },
    /// (r.md #54) 範囲ラウドネス解析の途中経過 (送信側でスロットル済み)。
    /// 進捗バーだけでなく、その時点までの数値と曲線も入っているので、
    /// レポート窓は走査に合わせて左から伸びていくグラフを描ける。
    LoudnessAnalysisProgress {
        project: ProjectKey,
        report: Box<crate::loudness_report::LoudnessReport>,
    },
    /// (r.md #54) 範囲ラウドネス解析の確定。
    ///
    /// `report` は走査が始まっていれば `Some` (中止でもそこまでの値が入る。
    /// 範囲全体の Integrated ではないので、受け側は `cancelled` を見て捨てる)。
    /// 走査に入る前に失敗した場合だけ `None` + `error`。
    LoudnessAnalysisComplete {
        project: ProjectKey,
        report: Option<Box<crate::loudness_report::LoudnessReport>>,
        error: Option<String>,
        cancelled: bool,
    },
    /// 焼き込みが live を止め、plugin の初期化を待っている (`AudioCommand::BounceClipFxOnline::clean_start` の echo)。
    /// 止めてから初期化するので、再生中に焼いても、初期化した後の音源に live のノートが届かない。
    BakeAwaitsPlugins { project: ProjectKey, request: u64 },
    /// 焼き終えて (中止も)、plugin が実時間の処理に戻るのを待っている。返事は [`AudioCommand::BakePluginsReleased`]
    /// (`request` は [`Self::BakeAwaitsPlugins`] と同じ番号)。戻すときに声の消える plugin があるので、live はその後で再開する。
    /// 止まっているのは全 project の live なので、project を持たない (焼いていたタブは、もう閉じているかもしれない)。
    BakeReleasesPlugins { request: u64 },
    /// Offline plugin-FX bounce finished (or failed).
    BounceClipFxComplete {
        project: ProjectKey,
        path: std::path::PathBuf,
        source_track: u32,
        source_clip: u32,
        error: Option<String>,
        frames: u64,
    },
    /// r.md #156: オーディオ入力の録音 1 回が終わり、WAV を書き終えた (`AudioCommand::StartAudioTakes` の返事)。
    AudioTakesFinished { project: ProjectKey, result: Box<crate::audio_take::AudioTakesFinished> },
    /// r.md #156: 録音中の途中経過 (レーンに伸びていく波形の山。録っている間、増えた分だけ届く)。
    AudioTakeProgress { project: ProjectKey, progress: Box<crate::audio_take::AudioTakeProgress> },
    /// セルへの録音の途中経過 (印が増えたとき)。
    CellTakeProgress { project: ProjectKey, progress: Box<crate::cell_take::CellTakeProgress> },
    /// セルへの録音 1 つが終わった (`AudioCommand::StartCellTake` の返事)。
    CellTakeFinished { project: ProjectKey, result: Box<crate::cell_take::CellTakeFinished> },
    /// (v29, `docs/plan_arch_refactor.md` §4) worker dispatch が
    /// `DISPATCH_TIMEOUT_MS` 内に完了せず、該当 device を quarantine した
    /// (以後 mix から外して無音バイパス)。 GUI は該当デバイスを可視化し、
    /// plugin_host respawn / 再ロードで解除する。
    ///
    /// `token` = 答えなかった instance。起こし直す前の plugin host の物についての知らせが、載せ直した後に届くことがある。
    PluginUnresponsive { device: DeviceAddr, token: InstanceToken },
    /// (v29) worker pool 全体の完了待ちが timeout した、または plugin_host の worker が詰まったまま予備の pair も
    /// 尽きた状態が続いた = plugin_host が応答不能 (ハード crash / ハング)。 GUI は plugin_host を respawn する。
    WorkerPoolStalled,
    /// [`AudioCommand::FilePreview`] の音が、素材の `from` 秒から出始めた。実時間の 1 秒に素材は `rate` 秒進み、`repeat` 秒 (素材の) で頭へ戻る。
    FilePreviewStarted { request: u64, from: f64, rate: f64, repeat: Option<f64> },
    /// 試聴が素材の終わりまで鳴った。
    FilePreviewEnded { request: u64 },
    /// 試聴できなかった (`reason` は人が読む 1 行)。
    FilePreviewFailed { request: u64, reason: String },
}

impl AudioEvent {
    /// この event が属する project (`None` = デバイス全体 / handshake)。daw_gui の
    /// 配送 (`tabs.get_mut(key)`) の SSoT。
    #[must_use]
    pub fn project(&self) -> Option<ProjectKey> {
        use AudioEvent::*;
        match self {
            ExportWavComplete { project, .. }
            | ExportWavProgress { project, .. }
            | LoudnessAnalysisProgress { project, .. }
            | LoudnessAnalysisComplete { project, .. }
            | BounceClipFxComplete { project, .. }
            | BakeAwaitsPlugins { project, .. }
            | AudioTakesFinished { project, .. }
            | AudioTakeProgress { project, .. }
            | CellTakeProgress { project, .. }
            | CellTakeFinished { project, .. } => Some(*project),
            PluginUnresponsive { device, .. } => Some(device.project),
            Hello { .. }
            | DeviceInfo(_)
            | AudioDevices(_)
            | DeviceRestartRequired { .. }
            | ChildDisconnected
            | BakeReleasesPlugins { .. }
            | FilePreviewStarted { .. }
            | FilePreviewEnded { .. }
            | FilePreviewFailed { .. }
            | WorkerPoolStalled => None,
        }
    }
}

// =====================================================================
// gui → daw_plugin_host
// =====================================================================

/// プラグインエディタの出し先 (docs/plan_daw_screen_mv.md §5.5)。両方 `false` なら、GUI を生かしたまま隠す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct EditorRoute {
    /// 自分の窓に出す。
    pub window: bool,
    /// daw_gui の本体の中に出す (入れ子の compositor が絵を送る)。
    pub panel: bool,
}

impl EditorRoute {
    pub const WINDOW: Self = Self { window: true, panel: false };
}

/// 戻らない長さがこれを超えたら、固まったと知らせる ([`PluginEvent::PluginHostStuck`])。
pub const PLUGIN_STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum PluginCommand {
    /// Handshake reply to `PluginEvent::Hello`.
    Ack,
    Session(AudioSession),
    /// Project directory (ARA WAV 解決等)。project ごと。daw_gui の frame 末 sync
    /// (`flush_song_sync`) が `LoadSong` の直前に送る。
    SetProjectDir { project: ProjectKey, dir: Option<std::path::PathBuf> },
    /// Reinitialise (deactivate→activate) loaded plugins to a clean state.
    /// `project = None` → 全 project (パニックボタン)、`Some` → その project だけ
    /// (書き出し前のクリーンスタート。他のタブの再生を乱さない)。
    /// 完了で `PluginEvent::PluginsReinitDone` を返す (`request` は echo。やめた描画への返事を、次の描画が自分の物と
    /// 取り違えないため)。
    ReinitAllPlugins { project: Option<ProjectKey>, request: u64 },
    /// 焼き込みの前に、鳴らす plugin だけを `ReinitAllPlugins` と同じ手順で初期化する (ほかのトラックの余韻を切らない)。
    /// 完了で `PluginEvent::DevicesReinitDone` を返す (`request` は echo)。
    ReinitDevices { project: ProjectKey, device_ids: Vec<u64>, request: u64 },
    /// r.md #156: session のサンプルレートが変わった (オーディオデバイスを開き直したらレートが違った)。
    /// 以後の activate はこのレートで行い、ロード済みの全 plugin をこのレートで activate し直す
    /// (`ReinitAllPlugins { project: None, .. }` と同じ手順。完了で `PluginsReinitDone { project: None, .. }`)。
    SetSessionSampleRate(u32),
    /// 全 loaded plugin の CLAP render mode を切り替える (export bookend)。
    /// オフライン描画はエンジン全体で 1 本なので project を持たない。
    SetRenderMode(RenderMode),
    /// 焼き込みの終わり: 全 plugin を `RenderMode::Realtime` に戻し、[`PluginEvent::BakeReleased`] を返す (`request` は echo)。
    ReleaseFromBake { request: u64 },
    /// Builtin plugin (`PluginFormat::Builtin`) に per-note metadata を
    /// flush する (`docs/plan_voicevox_synth.md` PR-V2.2)。
    SetBuiltinPluginNoteMetadata {
        device: DeviceAddr,
        bpm: f32,
        /// 塊 (= `/sing_frame_audio_query` 1 回) の長さ (秒)。アプリ設定
        /// (`app_config.json` の `voicevox_chunk_secs`) が SSoT で、
        /// `voicevox_phrase::{MIN,MAX}_CHUNK_SECS` にクランプ済みの値が来る。
        /// **合成結果を変える入力**なので、daw_gui 側の再送デデュープの比較対象に
        /// 含め、かつ **フレーズ WAV のキャッシュキーにも混ぜる**
        /// (`voicevox_cache::key_for_sing_phrase`)。両方に入れて初めて
        /// 「設定を変えたら音が変わる」が成立する (キーに入れないと、再送しても
        /// 全フレーズが cache hit して何も変わらない)。
        chunk_secs: f32,
        entries: Vec<crate::plugin_metadata::NoteMetadata>,
        /// (talk) 同トラックの `ClipContent::Text` 由来の読み上げ群。
        talk: Vec<crate::plugin_metadata::TalkMetadata>,
    },
    /// 歌唱 bounce / 曲全体の WAV 書き出しの前に builtin VOICEVOX の合成完了を
    /// 要求する。 完了で `PluginEvent::VocalSynthReady` (`request` は echo) が返る。
    PrepareVocalSynth { device: DeviceAddr, request: u64 },
    /// builtin VOICEVOX の合成順序ヒント。ここに近いフレーズから合成させる
    /// (本家 `selectPriorPhrase`: その位置を含む → 後ろ → 前)。
    ///
    /// **`SetBuiltinPluginNoteMetadata` に相乗りさせてはいけない** — あちらは
    /// daw_gui 側で `(bpm, chunk_secs, entries, talk)` の一致による再送デデュープが
    /// 掛かっており、playhead を比較に入れれば**トランスポートを動かすたびに再合成**、
    /// 入れなければ **playhead が永久に stale** になる。どちらも壊れているので、
    /// 合成をトリガしない専用の軽量メッセージにする。
    ///
    /// r.md #87: `playhead_beats` は **合成タイムラインの拍** —
    /// [`crate::plugin_metadata::NoteMetadata::start_beat`] と同じ座標系で、
    /// song の再生位置とは限らない。ランチャーのセルはアレンジの終端より後ろの
    /// 仮想区間 (`cell_base_beat`) に置かれるので、song の playhead を送ると
    /// **セルは常に最遠 = 最後**になり、撃っても当分歌わない。送り手
    /// (`daw_gui::AppData::vocal_synth_priority_beat`) が「その行がいま何を
    /// 鳴らす行か」で座標を選ぶ。 (名前は song の playhead を送っていた頃の名残)
    SetVocalSynthPriority { device: DeviceAddr, playhead_beats: f64 },
    /// builtin VOICEVOX に **鍵盤プレビューの 1 音** (`key` の高さ、歌手 `singer_id`) を用意させる。
    /// 歌声は合成済みのノートしか持たないので、鍵盤レーンの click 等 ([`AudioCommand::PreviewNoteOn`]) が
    /// 鳴らす高さは別に合成が要る。発音と消音は `PreviewNoteOn` / `PreviewNoteOff` が運び、こちらは
    /// 「その高さの音を持っておけ」だけ (既に持っていれば何もしない)。`singer_id == 0` は既定の歌手。
    /// 合成はトリガしない別物なので、`SetBuiltinPluginNoteMetadata` の再送デデュープにも合成の世代にも関わらない。
    PrepareVocalKeyPreview { device: DeviceAddr, key: u8, singer_id: u32 },
    /// Load / replace the plugin instance for `device` (安定 id、
    /// `Song.next_device_id` 採番 + project)。 `generation` は per-device 単調増加の
    /// 要求世代 — 応答 (`SlotPluginLoaded` / `SlotPluginLoadFailed`) に echo され、
    /// GUI は最新世代のみ受理する (A→B 連続差し替えの stale 応答 race 対策)。
    ///
    /// r.md #71 (プラグインのコピー / 移動): 所属 track は載せない。 host は
    /// device の帰属も順序も持たず、アドレスは `DeviceAddr` 一本 —
    /// 帰属を二重所有すると device を別トラックへ移した瞬間に host 側が stale に
    /// なり、「元トラックを削除したら移動先の device が破棄される」が起きる。
    SetSlotPlugin {
        device: DeviceAddr,
        format: PluginFormat,
        path: std::path::PathBuf,
        plugin_id: String,
        initial_state: Option<Vec<u8>>,
        /// `PluginInstance::controller_state`。
        controller_state: Option<Vec<u8>>,
        /// `PluginInstance::param_keys`。
        param_keys: Vec<ParamKey>,
        /// `PluginInstance::sound`。`initial_state` が無ければ読み込む。載っている物と番号が違えば、同じ plugin でも載せ直す。
        sound: Option<Box<crate::plugin_preset::LoadedSound>>,
        /// `PluginInstance::wired_aux_inputs`。
        wired_inputs: u8,
        generation: u64,
    },
    /// サイドチェインの配線が変わった (`PluginInstance::wired_aux_inputs`)。
    SetWiredInputs { device: DeviceAddr, wired: u8 },
    /// Remove the plugin instance for `device` if any.
    RemoveSlotPlugin { device: DeviceAddr },
    /// **タブを閉じたので、その project の instance を全部捨てる。**
    ///
    /// 列挙元は daw_gui の帳簿ではなく plugin_host 自身の `instances`
    /// (`DeviceAddr.project == project`) — open 応答が返る前の device も漏らさない。
    /// 閉じる 1 台ごとに通常の teardown と同じ event 列
    /// (`SlotPluginShmemReleased` → `SlotPluginUnloaded`) が返る。project の
    /// `SetProjectDir` も忘れる。
    ///
    /// 旧 `UnloadAllPlugins` (「別プロジェクトに切り替わった」) はこれに置き換わった:
    /// 複数タブでは「全部捨てる」場面が無く (respawn は子プロセス自体が新しい)、
    /// device_id の衝突は `DeviceAddr` が構造的に解いている。
    UnloadProject { project: ProjectKey },
    /// Ask the plugin_host to capture state for every device of `project` at once.
    /// Reply is `PluginEvent::AllPluginStates`. Used for project save.
    ///
    /// `request` は daw_gui が要求ごとに振る番号で、応答がそのまま返す。daw_gui は「いま待っている番号」の
    /// 応答だけを受ける — 応答を待ちきれずに破棄した要求の応答が後から届いても、次の要求の応答として
    /// 受け取らない (その間に device が増減していると、古い時点の state を保存してしまう)。
    RequestAllStates { project: ProjectKey, request: u64 },
    /// r.md #138: 鍵盤ごとの名前を取り直し、 前回送った内容から変わっていたら
    /// `PluginEvent::PluginKeyNames` を送る (変わっていなければ返事は無い)。 daw_gui が
    /// ピアノロールにその音源の鍵盤を出し始めたときに送る — 通知せずに名前を変える plugin の、
    /// エディタ窓を閉じたまま起きた変更を拾う。
    RefreshKeyNames { device: DeviceAddr },
    /// param の値 (`(id, 値)`) を、plugin の返す文字で聞く。答えは [`PluginEvent::PluginParamTexts`]。
    AskParamTexts { device: DeviceAddr, values: Vec<(u32, f64)> },
    /// ユーザーが打った文字を、plugin に値へ直してもらう。答えは同じ `request` の [`PluginEvent::PluginParamTextRead`]。
    ReadParamText { device: DeviceAddr, request: u64, param_id: u32, text: String },
    /// 内蔵 FM シンセを `values` (`(param の id, 値)`) にして `key` を 1 音鳴らした WAV を `path` に作る (ブラウザの試聴)。載っている
    /// plugin には触らない。済んだら同じ `request` の [`PluginEvent::Fm4Rendered`]。
    RenderFm4 { request: u64, values: Vec<(u32, f64)>, key: u8, path: std::path::PathBuf },
    /// Open the plugin editor (top-level window は plugin-host プロセス所有)。
    /// `title` is the window caption daw_gui composed (プロジェクト名込み —
    /// 背景タブの窓も開いたまま残るので、どのタブの窓かはタイトルで区別する)。
    ///
    /// r.md #65: `geometry` は前回このプロジェクトで閉じたときの窓の位置 /
    /// client サイズ (`ViewState.plugin_editor_windows` 由来、`None` = 初回)。
    /// 位置は常に復元し、**サイズは plugin_host が窓に枠を出したときだけ**復元する
    /// (`plugin_instance::should_offer_resize_frame`。固定サイズ GUI に前回のサイズを
    /// 押し付けない)。CLAP は `can_resize` の申告どおりで、GUI 手順 9 「resizable かつ
    /// 前回セッションのサイズが分かっているときだけ `set_size`」と同じ規約。VST3 は
    /// `canResize` が false でも枠を出すので、`checkSizeConstraint` で丸めてから復元する
    /// (2026-08-22 の 694e4d2a)。
    OpenSlotGuiEmbedded {
        device: DeviceAddr,
        title: String,
        geometry: Option<crate::model::EditorWindowGeometry>,
        /// Wayland の入れ子のエディタ (`--editor-shell nested`) の親にする本体窓の xdg-foreign v2 の handle
        /// (docs/plan_wayland_native.md §7.1)。`None` = 本体窓がまだ無い。
        owner_foreign_handle: Option<String>,
        route: EditorRoute,
    },
    CloseSlotGui { device: DeviceAddr },
    /// 開いているエディタの出し先を変える (窓が無ければ何もしない)。
    SetSlotGuiRoute { device: DeviceAddr, route: EditorRoute },
    /// 開いているエディタの大きさ (px) をプラグインに変えさせる。プラグインが受け付けない大きさは近い値になり、
    /// 大きさを変えられないプラグインなら [`PluginEvent::SlotGuiResizeRefused`] が返る。
    ResizeSlotGui { device: DeviceAddr, width: u32, height: u32 },
    /// 開いているエディタ窓のタイトルを差し替える (窓が無ければ何もしない)。タイトルの中身
    /// (トラックの表示名 / プロジェクト名) は開いた後にも変わる — r.md #133 で未命名トラックの
    /// 表示名は並び順の番号なので、上にトラックを足す・並べ替える・消すだけで変わる。
    /// daw_gui が差分を見て、変わったときだけ送る。
    SetSlotGuiTitle { device: DeviceAddr, title: String },
    /// r.md #55: **開いているエディタ窓を全部閉じる** (`Ctrl+Shift+W`)。全 project。
    ///
    /// 列挙元は daw_gui ではなく **窓を所有する plugin_host** (`instances` の
    /// `editor.is_some()`) — daw_gui 側の `open_plugin_guis` を列挙元にすると、
    /// open 応答が返る前の device が帳簿に載っておらず永久に閉じ残る。
    ///
    /// 閉じた 1 枚ごとに `SlotGuiClosed` が返るので、daw_gui 側の帳簿は
    /// 個別に ✕ を押したときとまったく同じ経路で整合する。
    CloseAllSlotGuis,
    /// r.md #36: プラグインエディタ窓で押されたとき daw_gui へ転送してよいキーの一覧。
    ///
    /// **キー割り当ての意味論は daw_gui の `SHORTCUTS` テーブルだけが持つ**。
    /// plugin-host は受け取った chord 列と押されたキー / 修飾を突き合わせるだけで、
    /// 「Space = 再生」 のような policy を一切知らない (= SSoT を割らない)。
    /// handshake 後に 1 度送り、 以後 SHORTCUTS が実行時に変わったら再送する。
    SetEditorForwardedKeys { chords: Vec<KeyChord> },
    /// r.md #36: この device のエディタ窓で **キーを一切横取りしない** (= REAPER の
    /// 「Send all keyboard input to plug-in」)。 Dear ImGui / 自前 OpenGL 系のように
    /// 「今テキスト入力中か」 を外から知る手段が原理的に無い GUI 用の逃げ道。
    SetEditorSendAllKeys { device: DeviceAddr, enabled: bool },
    /// Worker pool の plugin_host 側 open (audio 側と対で、同じ [`WorkerPoolSpec`] が送られる)。
    OpenWorkerPool(WorkerPoolSpec),
    CloseWorkerPool,
    /// (r.md #5 ARA2) Build/update the ARA document for the ARA-capable
    /// device so its model graph matches `clips` (audio sources / audio
    /// modifications / playback regions). The host edits the graph in place:
    /// objects whose persistent id is still present are kept (their live edits
    /// continue), missing ones are destroyed, new ones are created.
    SetupAraDocument {
        device: DeviceAddr,
        clips: Vec<AraClipSpec>,
        /// Project tempo (bpm) and time signature. Fed into the ARA musical
        /// context so the plug-in's editor grid aligns to the song.
        bpm: f64,
        time_sig: (u16, u16),
        /// Saved ARA edit archive (from `PluginInstance.ara_archive`). Restored
        /// only into the objects this update **creates** (a restore filter), so
        /// objects that already live in the document keep their live edits.
        /// `None` for a fresh document.
        archive: Option<Vec<u8>>,
        /// `archive` の目次 (`PluginInstance.ara_archive_ids`): 中にある object の今の id と書かれている id。
        archive_ids: Vec<crate::ara_ids::AraArchiveEntry>,
    },
    /// (r.md #5 ARA2) Tear down the ARA document/session for `device`.
    ClearAraDocument { device: DeviceAddr },
    /// (r.md #132 残件) クリップボードへ写した audio の take の Melodyne の編集を、**写した時点の状態** で取っておく
    /// (`project` の document に居る modification `modifications` の partial archive、前の写しは捨てる)。 元の
    /// プロジェクトを閉じた後に貼っても、貼った take は写した元の編集から始まる
    /// ([`AraModificationOrigin::project_id`] で引く)。
    SnapshotAraClipboard { project: ProjectKey, project_id: u64, modifications: Vec<String> },
    /// (r.md #132 残件) plug-in host に document の無い ARA device `device` (無効のトラックに居る / まだ組んでいない) の
    /// 保存したアーカイブ (`PluginInstance.ara_archive` と目次) を、そこから移す / 写す take の状態の元として預ける
    /// (daw_gui が、組み直す document に新しく現れる modification の状態をこのアーカイブが持つときだけ送る)。
    /// `plugin_id` の同じ device の document にだけ restore する。 同じ device の document を組むか、プロジェクトを
    /// 閉じると捨てる。
    KeepDormantAraArchive {
        device: DeviceAddr,
        plugin_id: String,
        archive: Vec<u8>,
        archive_ids: Vec<crate::ara_ids::AraArchiveEntry>,
    },
    /// (r.md #7 ARA2) Update only the playback-region placements of an
    /// existing ARA document (matched by `region_key`).
    UpdateAraRegions {
        device: DeviceAddr,
        regions: Vec<AraRegionUpdate>,
    },
    /// (r.md #61) **プロセスを正常終了しろ**。daw_gui の終了シーケンス
    /// (`daw_gui::shutdown`) だけが送る。
    ///
    /// これは「全 plugin の unload + worker pool 停止 + プロセス終了」の
    /// **合成**であり、unload の実装は [`PluginCommand::UnloadProject`] と
    /// **同じ 1 本** (`teardown_device` → `teardown_plugin`) を通る。列挙元も同じく
    /// plugin_host 自身の `instances` なので、daw_gui の帳簿には一切依存しない。
    /// 「全部畳め」の実装が 2 つに割れないよう、
    /// このコマンドは *追加で何をするか* (pool 停止 + exit) だけを足す。
    ///
    /// 完了の真実源は **プロセスの exit そのもの**で、返信 event は用意しない
    /// — 「返事を書けた」と「plugin を unload し終えた」は別の事実で、親が欲しい
    /// 保証は後者だけだから (親は `Child::try_wait` で観測する)。
    ///
    /// 親が crash した場合の pipe EOF 経路も同じ teardown に合流する。
    Shutdown,
}

// =====================================================================
// daw_plugin_host → gui
// =====================================================================

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum PluginEvent {
    Hello {
        pid: u32,
        /// ビルド世代検証 (module doc 参照)。
        protocol_fingerprint: u64,
    },
    /// IPC pipe 切断の synthetic event (`AudioEvent::ChildDisconnected` 同様)。
    ChildDisconnected,
    /// r.md #36: プラグインエディタ窓でキーが転送対象のキーが押されたので
    /// daw_gui へ返す。 daw_gui は自分の `SHORTCUTS` で chord → shortcut 名を解決し、
    /// メインウィンドウで押されたのと同じ経路 (`take_shortcut`) に合流させる。Ctrl+W だけは
    /// `device` のエディタを閉じる (`ForwardedKey::CloseEditor`)。
    ///
    /// X11 のプラグインは「このキーは要らない」を返さないので、転送するキー ([`PluginCommand::SetEditorForwardedKeys`])
    /// はプラグインより先に plugin-host が取る (`daw_plugin_host::editor_keys`)。
    EditorKey { device: DeviceAddr, chord: KeyChord },
    /// r.md #49: このプロセスが所有する窓 (= プラグインエディタ) がアクティブになった /
    /// 非アクティブになった。
    ///
    /// エディタ窓は **daw_plugin_host が作る top-level** (owner は daw_gui の本体窓、r.md #65) なので、エディタを
    /// 触っている間の前面窓は daw_plugin_host の窓になる。よって「プラグイン GUI を触っている間もアプリはアクティブ」を
    /// daw_gui 内の情報だけで判定することは**原理的にできず**、このプロセスが自分で報告するしかない。
    HostWindowsActive(bool),
    /// プラグインのエディタ窓の上で主ボタンが押された (`true`) / 離された (`false`)。エディタは別プロセスの窓なので、
    /// daw_gui は「窓の外で押している」(OS ファイルドラッグ / 値だけを出すプラグインの gesture 推定) をこれで知る。
    EditorPointer { down: bool },
    /// Reply to `PluginCommand::ReinitAllPlugins` (`project` は要求の echo)。
    PluginsReinitDone { project: Option<ProjectKey>, request: u64 },
    /// Reply to `PluginCommand::ReleaseFromBake`.
    BakeReleased { request: u64 },
    /// Reply to `PluginCommand::ReinitDevices`.
    DevicesReinitDone { project: ProjectKey, request: u64 },
    /// `PrepareVocalSynth` への返事 (`request` は echo)。`finished` = 要求の時点の歌を描き終えた。`false` は、
    /// 進まないので待つのをやめたか、待つ間に plugin が降りた。
    VocalSynthReady { device: DeviceAddr, request: u64, finished: bool },
    /// Plugin-host confirmed `SetSlotPlugin` and reported the descriptor
    /// that actually loaded. `shmem_id` names the `ProcessData` shmem so
    /// daw_audio can `OpenShared` it; `token` は worker dispatch / metrics slot で
    /// この instance を名指しする 1 ワード (daw_gui が `OpenPluginShmem` へ写す)。
    ///
    /// `state_load_error` は saved state の復元失敗理由 (`None` = 新規 or
    /// 成功)。同じ plugin が既に居て読み込み直さない再 emit でも、読み込んだときの結果を言い直す。
    /// `generation` は要求の echo (最新世代のみ受理)。
    SlotPluginLoaded {
        device: DeviceAddr,
        id: String,
        name: String,
        shmem_id: String,
        token: InstanceToken,
        state_load_error: Option<String>,
        /// パラアウト: how many `is_main=false` audio output ports this
        /// plugin declared (0 for the common single-out case)。
        aux_output_count: u8,
        /// r.md #110: how many `is_main=false` audio **input** ports (= sidechain
        /// 候補) this plugin declared。 inspector の SC 制御の表示 gate。
        aux_input_count: u8,
        /// 読み込んだ instance が実際に持つ port 構成 (note / audio の入出力)。daw_gui は
        /// プロジェクトに保存された写しより優先する (写しは、port の調べが失敗していた頃の値で
        /// 固まることがある)。`None` = instance からは分からない (builtin など)。
        ports: Option<crate::port_config::PortConfig>,
        generation: u64,
    },
    /// 載っている plugin の音・ノートの口が変わった (プラグインは止まっている間に口を増減できる。activate のたびに数え直す)。
    PluginPortsChanged { device: DeviceAddr, ports: crate::port_config::PluginPorts },
    /// `SetSlotPlugin` の load が失敗した。 song の slot は touch されない。
    SlotPluginLoadFailed {
        device: DeviceAddr,
        plugin_id: String,
        reason: String,
        generation: u64,
    },
    /// 載っていた plugin を初期化し直せず、外した (音は出ない)。設定を持った instance は host に残り、同じ plugin の
    /// `SetSlotPlugin` でもう一度起こす。初期化を頼んだもの (`ReinitAllPlugins` / `ReinitDevices`) なら、完了の返事より先に届く。
    SlotPluginLost { device: DeviceAddr, reason: String },
    /// 作り直した plugin に、直前の設定を全部は引き継げなかった (取り出しに失敗した。前に保存した・読み込んだ設定で補う)。
    PluginStateNotCarried { device: DeviceAddr, reason: String },
    /// Reply to `RequestAllStates { project, request }`: one entry per loaded device of that project.
    /// `request` は要求の番号をそのまま返す。
    AllPluginStates { project: ProjectKey, request: u64, entries: Vec<SlotState> },
    /// 全部は集まらないまま [`PLUGIN_STUCK_AFTER`] たった `RequestAllStates` の、ここまでの分 (前に送った分は除く)。集まれば、続けて
    /// 全部入りの `AllPluginStates` が来る。
    PluginStatesSoFar { project: ProjectKey, request: u64, entries: Vec<SlotState> },
    /// plugin host の main thread が、`device` のプラグインの呼び出しから [`PLUGIN_STUCK_AFTER`] の間戻らない (`None` = どれか
    /// 分からない)。その間はどのプラグインも命令に答えない。
    PluginHostStuck { device: Option<DeviceAddr> },
    /// [`Self::PluginHostStuck`] の後で、戻ってきた。
    PluginHostBack,
    /// [`PluginCommand::RenderFm4`] が済んだ。できなかったら `error` に理由。
    Fm4Rendered { request: u64, error: Option<String> },
    /// r.md #65: エディタ窓のジオメトリ。open 直後 / **rect が変わったとき** /
    /// close 直前に送る。ドラッグ中は変化が続くので、止まってから 1 回届く
    /// (`EditorWindow::take_geometry_change`)。
    ///
    /// 窓を所有するのは plugin_host なので、位置 / サイズの一次情報はここにしか
    /// 無い。daw_gui はこれを `plugin_editor_windows` に貯め、保存時に
    /// `ViewState` へ書き出して次回 open で復元する。
    ///
    /// 旧 `SlotGuiOpened { width, height }` はこれに置き換えた: 受け手
    /// (`on_gui_opened`) が空実装で「開いた」以上の意味を運んでおらず、
    /// 同じ内容を 2 つの message で表す方が SSoT を割る。
    SlotGuiGeometry {
        device: DeviceAddr,
        geometry: crate::model::EditorWindowGeometry,
    },
    /// [`PluginCommand::ResizeSlotGui`] に応じられない (大きさが固定のエディタ)。
    SlotGuiResizeRefused { device: DeviceAddr },
    /// Plugin-initiated close (X button handled by plugin, or `closed`).
    SlotGuiClosed { device: DeviceAddr },
    /// Plugin host がこの device の `ProcessData` shmem を破棄した。
    /// **teardown のたびに必ず先行して発火する** (replace = 同 device に別
    /// plugin を載せ直す経路も含む)。 daw_gui はこれを受けて
    /// `AudioCommand::ClosePluginShmem` を daw_audio に転送し、
    /// audio engine の stale mapping を落とす。
    ///
    /// 「shmem が死んだ」 は 「device が空になった」 ([`Self::SlotPluginUnloaded`])
    /// とは**別の事実**なので別 event にしてある。 replace 経路で前者だけを
    /// 送らないと、 daw_audio が **旧** mapping へ入力を書き、 plugin_host の
    /// worker は registry の **新** mapping を読む窓が開く (数バッファ分の
    /// 無音 / 取りこぼし)。 close が先行していれば daw_audio 側 entry が
    /// 一時的に消え、 RT はその device を skip する (= ロード完了までの
    /// dispatch 抑止)。
    SlotPluginShmemReleased { device: DeviceAddr },
    /// Plugin host destroyed a plugin instance (`RemoveSlotPlugin` /
    /// `UnloadProject` 経由)。 daw_gui はこれを受けて daw_gui ローカルの bookkeeping
    /// (`loaded_devices` / latency 等) を片付ける。 shmem の解放は必ず先行する
    /// [`Self::SlotPluginShmemReleased`] が担う (SSoT — 二重に送らない)。
    SlotPluginUnloaded { device: DeviceAddr },
    /// Plugin が報告した自身の processing latency (samples 単位)。 activate
    /// 直後、restart / reinit 完了直後、載ったままの plugin への `SetSlotPlugin` で発火。 daw_gui は
    /// これを [`AudioCommand::SetDeviceLatency`] としてそのまま engine へ中継し、
    /// engine が PDC を再計算する (集計も保存もしない — r.md #9)。
    PluginLatencyChanged { device: DeviceAddr, samples: u32, from_song: bool },
    /// プラグインが答えた響きの長さ。[`Self::PluginLatencyChanged`] の直後に必ず続き、daw_gui は
    /// [`AudioCommand::SetDeviceTail`] へ中継する。
    PluginTailChanged { device: DeviceAddr, tail: TailLength },
    /// Plugin の parameter 一覧。 activate 完了直後に 1 度、 rescan 要求で
    /// 再送。
    /// **埋め込み GUI の有無はここに載せない。** それは plugin の**クラス**の性質で、
    /// SSoT は plugin DB の `PluginEntry::has_embedded_gui` (scan 時に probe が 1 回埋める)。
    /// instance ごとに聞くと VST3 では `createView` = エディタ実体の生成になり、
    /// 1 本あたり +130 MiB / +860 ms 払う (`port_config::PluginProbe` の doc)。
    PluginParamList {
        device: DeviceAddr,
        params: Vec<PluginParamInfo>,
    },
    /// r.md #138: plugin が申告する鍵盤ごとの名前 (key 昇順・重複なし。空 = 申告なし)。
    /// load 直後に 1 度、 CLAP `clap_host_note_name.changed` / VST3
    /// `IUnitHandler::notifyProgramListChange` で再送。 通知しない plugin のために、 エディタ窓が
    /// 開いている間と `PluginCommand::RefreshKeyNames` を受けたときに plugin host が取り直し、
    /// 変わっていたら再送する。 daw_gui はピアノロールの鍵盤に
    /// 描くだけで Song には保存しない (plugin からの派生情報)。
    PluginKeyNames {
        device: DeviceAddr,
        names: Vec<KeyName>,
    },
    /// 全 param の今の値 (`(id, 値)`、単位は [`PluginParamInfo`] と同じ)。読み込み・初期化し直しの後と、値がまとめて変わったと
    /// plugin が知らせたとき (プリセットの切り替えなど) に来る。ユーザーのつまみの操作ではない。
    PluginParamValues {
        device: DeviceAddr,
        values: Vec<(u32, f64)>,
    },
    /// [`PluginCommand::AskParamTexts`] の答え (聞いた値の全部)。`None` = 出せる文字が無い。
    PluginParamTexts {
        device: DeviceAddr,
        texts: Vec<(u32, f64, Option<String>)>,
    },
    /// [`PluginCommand::ReadParamText`] の答え。`None` = plugin が読めない文字。
    PluginParamTextRead {
        device: DeviceAddr,
        request: u64,
        value: Option<f64>,
    },
    /// Plugin GUI で knob を **touch** した通知。
    PluginParamTouched {
        device: DeviceAddr,
        param_id: u32,
        display_name: String,
    },
    /// Plugin GUI 内で parameter 値が変更された通知。
    PluginParamValueChanged {
        device: DeviceAddr,
        param_id: u32,
        value: f64,
    },
    /// Plugin GUI で knob を release した通知 (gesture end)。
    PluginParamGestureEnd { device: DeviceAddr, param_id: u32 },
    /// r.md #160: **ユーザーがプラグインの窓の中で中身を変えた**、という plugin の報告。daw_gui はそのタブを
    /// 未保存 (`*`) にする (plugin の state は Song の外にあるので、Song の編集としては見えない)。
    ///
    /// 送る条件は plugin host が決める (`daw_plugin_host::user_edit` が正本): 報告の口 (param の値 /
    /// CLAP `mark_dirty` / VST3 `setDirty`・`restartComponent(kParamValuesChanged)` …) のどれかが来て、
    /// かつその device のエディタ窓が開いていて、直前に plugin host の窓 (どの plugin の窓かは区別しない) へ
    /// 入力があったとき。daw_gui が state を取り直す (`RequestAllStates`) たびに device あたり 1 回だけ来る。
    /// 読み込みの state 復元や、host が書いたオートメーションへの反応はここに来ない。
    PluginStateChanged { device: DeviceAddr },
    /// builtin VOICEVOX plugin の合成スレッドの状態遷移 + 進捗。
    VoicevoxSynthStatus {
        device: DeviceAddr,
        progress: VocalSynthProgress,
    },
}

impl PluginEvent {
    /// この event が属する project (`None` = プロセス全体 / handshake)。daw_gui の
    /// 配送 (`tabs.get_mut(key)`) の SSoT。
    #[must_use]
    pub fn project(&self) -> Option<ProjectKey> {
        use PluginEvent::*;
        match self {
            EditorKey { device, .. }
            | VocalSynthReady { device, .. }
            | SlotPluginLoaded { device, .. }
            | PluginPortsChanged { device, .. }
            | SlotPluginLoadFailed { device, .. }
            | SlotPluginLost { device, .. }
            | PluginStateNotCarried { device, .. }
            | SlotGuiGeometry { device, .. }
            | SlotGuiResizeRefused { device }
            | SlotGuiClosed { device }
            | SlotPluginShmemReleased { device }
            | SlotPluginUnloaded { device }
            | PluginLatencyChanged { device, .. }
            | PluginTailChanged { device, .. }
            | PluginParamList { device, .. }
            | PluginKeyNames { device, .. }
            | PluginParamValues { device, .. }
            | PluginParamTexts { device, .. }
            | PluginParamTextRead { device, .. }
            | PluginParamTouched { device, .. }
            | PluginParamValueChanged { device, .. }
            | PluginParamGestureEnd { device, .. }
            | PluginStateChanged { device }
            | VoicevoxSynthStatus { device, .. } => Some(device.project),
            AllPluginStates { project, .. } | PluginStatesSoFar { project, .. } | DevicesReinitDone { project, .. } => Some(*project),
            PluginsReinitDone { project, .. } => *project,
            Hello { .. } | ChildDisconnected | PluginHostStuck { .. } | PluginHostBack | Fm4Rendered { .. } | HostWindowsActive(_) | EditorPointer { .. } | BakeReleased { .. } => None,
        }
    }
}

/// builtin VOICEVOX 合成の進捗。`(busy, failure)` だけだった報告を、フレーズ単位の
/// 残件数とクリップ帰属まで含む 1 つの形に統一する (callback の引数と IPC の payload が
/// 同じ型 = SSoT)。
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode, Default)]
pub struct VocalSynthProgress {
    /// 合成中か。
    pub busy: bool,
    /// 直近試行の失敗種別 (engine 到達可否で区別)。
    pub failure: VocalSynthFailure,
    /// 未完了フレーズ数 (talk の 1 発話も 1 件として数える)。
    pub pending: u32,
    /// この job の総フレーズ数。`pending / total` は **percent にしない**
    /// (HTTP は中間進捗を返さない = 偽の % を出さない、という既存判断を維持)。
    pub total: u32,
    /// 未完了フレーズ / 未完了 talk 発話が掛かっている clip id (昇順・重複なし)。
    /// クリップ上スピナーを「そのクリップに未完了の仕事があるときだけ」点けるために使う。
    /// 歌唱は `voicevox_phrase::Phrase::clip_ids`、talk は
    /// `plugin_metadata::TalkMetadata::clip_id` から集める — talk を入れ忘れると
    /// Text クリップのスピナーが消える。
    pub pending_clips: Vec<u32>,
}

/// builtin VOICEVOX 合成の失敗種別。engine に**到達できない** (未起動 / 起動途中 /
/// timeout = transient、retry する) のか、engine は**到達できたが入力を拒否**した
/// (HTTP 4xx/5xx = 例: 不正な歌詞。同 job を retry しても無駄なので retry しない) のかを
/// 区別する。後者を「engine 未接続」と誤表示しない / 無限 retry しないための SSoT。
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode, Default)]
pub enum VocalSynthFailure {
    /// 直近試行は失敗していない (成功 or まだ試行なし)。
    #[default]
    None,
    /// engine に到達できない (接続拒否 / timeout / 未起動・起動途中)。transient。
    Unreachable,
    /// engine は応答したが入力を拒否した (HTTP 4xx/5xx)。`detail` は VOICEVOX が返した
    /// 短い理由 (例: `lyricが不正です: ー`)。同じ入力での retry はしない (編集し直しを待つ)。
    Rejected { detail: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1: ProjectKey = ProjectKey(1);
    const P2: ProjectKey = ProjectKey(2);

    fn roundtrip<T>(msg: &T) -> T
    where
        T: Encode + Decode<()>,
    {
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(msg, config).unwrap();
        let (decoded, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        decoded
    }

    #[test]
    fn protocol_fingerprint_is_nonzero() {
        assert_ne!(PROTOCOL_FINGERPRINT, 0);
    }

    #[test]
    fn child_kind_as_str() {
        assert_eq!(ChildKind::Audio.as_str(), "audio");
        assert_eq!(ChildKind::PluginHost.as_str(), "plugin_host");
    }

    #[test]
    fn audio_hello_roundtrip() {
        let msg = AudioEvent::Hello {
            pid: 12345,
            protocol_fingerprint: PROTOCOL_FINGERPRINT,
        };
        assert_eq!(roundtrip(&msg), msg);
    }

    #[test]
    fn plugin_hello_roundtrip() {
        let msg = PluginEvent::Hello {
            pid: 4242,
            protocol_fingerprint: PROTOCOL_FINGERPRINT,
        };
        assert_eq!(roundtrip(&msg), msg);
    }

    #[test]
    fn audio_command_transport_roundtrip() {
        assert_eq!(roundtrip(&AudioCommand::Ack), AudioCommand::Ack);
        let play = AudioCommand::Play { project: P1, preroll_samples: 7 };
        assert_eq!(roundtrip(&play), play);
        assert_eq!(roundtrip(&AudioCommand::Stop { project: P2 }), AudioCommand::Stop { project: P2 });
    }

    #[test]
    fn load_song_roundtrip() {
        let msg = AudioCommand::LoadSong { project: P1, song: crate::model::Song::default() };
        assert_eq!(roundtrip(&msg), msg);
    }

    /// `docs/plan_project_tabs.md` §2: project を持つ / 持たない command の仕分けは
    /// `AudioCommand::project` が SSoT。デバイス全体の command だけが `None`。
    #[test]
    fn audio_command_project_addressing() {
        assert_eq!(AudioCommand::OpenProject { project: P2 }.project(), Some(P2));
        assert_eq!(AudioCommand::CloseProject { project: P2 }.project(), Some(P2));
        assert_eq!(AudioCommand::SeekTo { project: P1, samples: 3 }.project(), Some(P1));
        assert_eq!(
            AudioCommand::OpenSamplerRing {
                shmem_id: "x".into(),
                source: SamplerSource::Track {
                    project: P2,
                    tap: crate::model::AudioTap::post_fader(1),
                },
            }
            .project(),
            Some(P2)
        );
        assert_eq!(
            AudioCommand::OpenSamplerRing { shmem_id: "x".into(), source: SamplerSource::Master }
                .project(),
            None
        );
        for global in [
            AudioCommand::Ack,
            AudioCommand::Panic,
            AudioCommand::PanicRelease,
            AudioCommand::CancelExport,
            AudioCommand::SetAppActive(true),
            AudioCommand::SetRenderAhead(true),
            AudioCommand::CloseWorkerPool,
            AudioCommand::SamplerPreviewStop,
            AudioCommand::FilePreviewStop,
            AudioCommand::Shutdown,
        ] {
            assert_eq!(global.project(), None, "{global:?}");
        }
    }

    #[test]
    fn audio_event_project_addressing() {
        assert_eq!(
            AudioEvent::ExportWavProgress { project: P1, done: 1, total: 2 }.project(),
            Some(P1)
        );
        assert_eq!(
            AudioEvent::PluginUnresponsive { device: DeviceAddr::new(P2, 7), token: InstanceToken(3) }.project(),
            Some(P2)
        );
        assert_eq!(AudioEvent::WorkerPoolStalled.project(), None);
        assert_eq!(AudioEvent::ChildDisconnected.project(), None);
    }

    #[test]
    fn plugin_event_project_addressing() {
        assert_eq!(
            PluginEvent::SlotGuiClosed { device: DeviceAddr::new(P2, 3) }.project(),
            Some(P2)
        );
        assert_eq!(
            PluginEvent::AllPluginStates { project: P1, request: 1, entries: vec![] }.project(),
            Some(P1)
        );
        assert_eq!(PluginEvent::PluginsReinitDone { project: None, request: 0 }.project(), None);
        assert_eq!(PluginEvent::PluginsReinitDone { project: Some(P1), request: 0 }.project(), Some(P1));
        assert_eq!(PluginEvent::HostWindowsActive(true).project(), None);
    }

    /// r.md #49: アイドル省電力の 2 本の新 wire。
    #[test]
    fn idle_power_roundtrip() {
        for active in [true, false] {
            assert_eq!(
                roundtrip(&AudioCommand::SetAppActive(active)),
                AudioCommand::SetAppActive(active)
            );
            assert_eq!(
                roundtrip(&PluginEvent::HostWindowsActive(active)),
                PluginEvent::HostWindowsActive(active)
            );
        }
    }

    /// wire を渡る `Song` は blob-less であること (`PluginInstance` の手書き
    /// Encode が `state` / `ara_archive` を構造的に除外する)。MB 級 blob を
    /// 持つ Song でも LoadSong の encoded size は KB 級に留まり、decode 側は
    /// blob フィールドを常に `None` で受ける。
    #[test]
    fn load_song_wire_form_is_blob_less() {
        use crate::model::{PluginInstance, Song, Track};
        use crate::plugin_format::PluginFormat;

        let mut song = Song::default();
        let mut dev = PluginInstance::new("test.reverb".into(), PluginFormat::Clap);
        dev.id = 1;
        dev.state = Some(vec![0xAB; 4 * 1024 * 1024].into());
        dev.controller_state = Some(vec![0xEF; 4 * 1024 * 1024].into());
        dev.ara_archive = Some(vec![0xCD; 4 * 1024 * 1024].into());
        dev.param_keys = (0..8_000).map(|i| (i, format!("port_symbol_{i}"))).collect();
        song.tracks.push(Track {
            id: 1,
            devices: vec![dev.into()],
            ..Track::default()
        });

        let cfg = bincode::config::standard();
        let bytes = bincode::encode_to_vec(AudioCommand::LoadSong { project: P1, song }, cfg).unwrap();
        assert!(
            bytes.len() < 64 * 1024,
            "LoadSong with 12MB of blobs must stay small on the wire, got {} bytes",
            bytes.len()
        );
        let (decoded, _): (AudioCommand, usize) =
            bincode::decode_from_slice(&bytes, cfg).unwrap();
        let AudioCommand::LoadSong { project, song: s } = decoded else {
            panic!("expected LoadSong");
        };
        assert_eq!(project, P1);
        let d = s.tracks[0].devices[0].as_plugin().expect("plugin device");
        assert_eq!(d.id, 1);
        assert!(d.state.is_none());
        assert!(d.controller_state.is_none());
        assert!(d.ara_archive.is_none());
    }

    #[test]
    fn export_wav_complete_roundtrip() {
        let ok = AudioEvent::ExportWavComplete { project: P1, error: None, cancelled: false };
        assert_eq!(roundtrip(&ok), ok);
        let cancelled = AudioEvent::ExportWavComplete { project: P1, error: None, cancelled: true };
        assert_eq!(roundtrip(&cancelled), cancelled);
        let failed = AudioEvent::ExportWavComplete {
            project: P2,
            error: Some("render failed".to_string()),
            cancelled: false,
        };
        assert_eq!(roundtrip(&failed), failed);
    }

    #[test]
    fn plugin_unresponsive_roundtrip() {
        let msg = AudioEvent::PluginUnresponsive { device: DeviceAddr::new(P1, 77), token: InstanceToken(3) };
        assert_eq!(roundtrip(&msg), msg);
        assert_eq!(roundtrip(&AudioEvent::WorkerPoolStalled), AudioEvent::WorkerPoolStalled);
    }

    #[test]
    fn set_slot_plugin_roundtrip() {
        let msg = PluginCommand::SetSlotPlugin {
            device: DeviceAddr::new(P2, 42),
            format: PluginFormat::Clap,
            path: std::path::PathBuf::from("C:/plugins/test.clap"),
            plugin_id: "test.synth".into(),
            initial_state: Some(vec![1, 2, 3]),
            controller_state: Some(vec![4]),
            param_keys: vec![(3, "gain".into())],
            sound: Some(Box::new(crate::plugin_preset::LoadedSound::new(crate::plugin_preset::PresetAddr::Clap { file: None, load_key: Some("1".into()) }))),
            wired_inputs: 2,
            generation: 9,
        };
        assert_eq!(roundtrip(&msg), msg);
        let msg = PluginCommand::SetWiredInputs { device: DeviceAddr::new(P2, 42), wired: 1 };
        assert_eq!(roundtrip(&msg), msg);
    }

    /// r.md #65: エディタ窓のジオメトリは wire を渡って往復する
    /// (daw_gui → plugin_host が復元値、plugin_host → daw_gui が観測値)。
    /// 位置は **マルチモニタで負値になり得る**ので、そこも往復させる。
    #[test]
    fn editor_window_geometry_roundtrips_both_directions() {
        let geometry = crate::model::EditorWindowGeometry {
            x: -1920,
            y: -8,
            width: 1105,
            height: 687,
        };
        let device = DeviceAddr::new(P1, 42);
        let open = PluginCommand::OpenSlotGuiEmbedded {
            device,
            title: "Plugin — Renoise Redux".to_string(),
            geometry: Some(geometry),
            owner_foreign_handle: None,
            route: EditorRoute::WINDOW,
        };
        assert_eq!(roundtrip(&open), open);
        // 初回 open (保存値なし) かつ本体窓もまだ無い。
        let fresh = PluginCommand::OpenSlotGuiEmbedded {
            device,
            title: "Plugin — Test".to_string(),
            geometry: None,
            owner_foreign_handle: Some("wayland-handle".to_string()),
            route: EditorRoute::WINDOW,
        };
        assert_eq!(roundtrip(&fresh), fresh);
        let report = PluginEvent::SlotGuiGeometry { device, geometry };
        assert_eq!(roundtrip(&report), report);
    }

    #[test]
    fn all_plugin_states_roundtrip() {
        let msg = PluginEvent::AllPluginStates {
            project: P2,
            request: 7,
            entries: vec![
                SlotState {
                    sound: 0,
                    device_id: 1,
                    data: Some(vec![1, 2, 3, 4]),
                    controller_state: Some(vec![5]),
                    param_keys: vec![(3, "gain".into())],
                    ara_archive: None,
                    error: None,
                    unanswered: false,
                    editor_touch: 3,
                    window_edits: WindowEdits::Taken,
                },
                SlotState {
                    sound: 0,
                    device_id: 9,
                    data: None,
                    controller_state: None,
                    param_keys: vec![],
                    ara_archive: None,
                    error: Some("state save failed".to_string()),
                    unanswered: true,
                    editor_touch: 0,
                    window_edits: WindowEdits::Reported,
                },
            ],
        };
        assert_eq!(roundtrip(&msg), msg);
    }

    #[test]
    fn plugin_param_list_roundtrip() {
        let msg = PluginEvent::PluginParamList {
            device: DeviceAddr::new(P1, 3),
            params: vec![PluginParamInfo {
                id: 100,
                name: "Gain".to_string(),
                module: "Mixer".to_string(),
                min_value: 0.0,
                max_value: 1.0,
                default_value: 0.5,
                flags: plugin_param_flags::AUTOMATABLE,
            }],
        };
        assert_eq!(roundtrip(&msg), msg);
    }

    #[test]
    fn builtin_note_metadata_roundtrip() {
        let msg = PluginCommand::SetBuiltinPluginNoteMetadata {
            device: DeviceAddr::new(P1, 9),
            bpm: 128.0,
            chunk_secs: 60.0,
            entries: vec![crate::plugin_metadata::NoteMetadata {
                note_id: 0,
                start_beat: 0.0,
                duration_beats: 1.0,
                pitch: 60,
                lyric: "あ".to_string(),
                clip_id: 5,
                speaker_id: 3061,
                cell_base_beat: 0.0,
            }],
            talk: vec![crate::plugin_metadata::TalkMetadata {
                start_beat: 4.0,
                text: "こんにちは".to_string(),
                speaker_id: 3,
                speed_scale: 1.1,
                pitch_scale: 0.0,
                intonation_scale: 1.0,
                volume_scale: 1.0,
                clip_id: 7,
                cell_base_beat: 0.0,
            }],
        };
        assert_eq!(roundtrip(&msg), msg);
    }

    #[test]
    fn vocal_synth_progress_roundtrip() {
        let msg = PluginEvent::VoicevoxSynthStatus {
            device: DeviceAddr::new(P1, 4),
            progress: VocalSynthProgress {
                busy: true,
                failure: VocalSynthFailure::Rejected {
                    detail: "lyricが不正です: ー".to_string(),
                },
                pending: 3,
                total: 11,
                pending_clips: vec![2, 5, 9],
            },
        };
        assert_eq!(roundtrip(&msg), msg);
        // Default は「idle・失敗なし・件数 0」。stop 時の報告に使う。
        assert_eq!(VocalSynthProgress::default().failure, VocalSynthFailure::None);
        assert!(!VocalSynthProgress::default().busy);
    }

    #[test]
    fn vocal_synth_priority_roundtrip() {
        let msg = PluginCommand::SetVocalSynthPriority {
            device: DeviceAddr::new(P2, 12),
            playhead_beats: 37.25,
        };
        assert_eq!(roundtrip(&msg), msg);
    }

    #[test]
    fn slot_plugin_loaded_carries_token() {
        let msg = PluginEvent::SlotPluginLoaded {
            device: DeviceAddr::new(P2, 5),
            id: "x".into(),
            name: "X".into(),
            shmem_id: "daw_01_process_data_1_5_17".into(),
            token: InstanceToken(17),
            state_load_error: None,
            aux_output_count: 0,
            aux_input_count: 1,
            ports: Some(crate::port_config::PortConfig {
                has_note_input: true,
                has_audio_output: true,
                ..Default::default()
            }),
            generation: 3,
        };
        assert_eq!(roundtrip(&msg), msg);
    }
}
