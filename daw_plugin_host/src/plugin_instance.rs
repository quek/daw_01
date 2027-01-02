//! Format-agnostic plugin interfaces (`docs/plan_arch_refactor.md` §6).
//!
//! Split-half design (clack 方式): 1 つのロード済み plugin は 2 つの Rust
//! オブジェクトで表現される。
//!
//! - [`LoadedPlugin`] — **main half**。plugin-main thread が所有する
//!   `Box<dyn LoadedPlugin>`。lifecycle (activate / deactivate /
//!   start・stop_processing)、state save/load、GUI、ARA、param 列挙など
//!   main-thread API を持つ。
//! - [`AudioProcessorHalf`] — **audio half**。`process()` が触る状態
//!   (入出力 planar buffer、event scratch、param cache、collected out
//!   events) だけを持つ別 heap allocation。worker pool の registry には
//!   こちら ([`AudioHalf`] = `Arc<UnsafeCell<Box<dyn AudioProcessorHalf>>>`
//!   相当) を渡す。
//!
//! これにより「worker が `&mut *raw` で process() 実行中に、plugin-main が
//! 同一オブジェクトへ `&mut` / `&` を発行する」旧構造の aliasing UB が型で
//! 消える: 並行に走り得る main-thread 呼び出し (state_save / ARA notify /
//! GUI / set_note_metadata) は main half のフィールドしか触らず、worker は
//! audio half のフィールドしか触らない。両 half は生の FFI ポインタ
//! (CLAP `*const clap_plugin` / VST3 `ComPtr`) を共有するが、その先の状態は
//! CLAP / VST3 仕様の thread partitioning (main-thread API vs audio-thread
//! API) が分離を保証する (Rust の aliasing model の外)。
//!
//! # `AudioHalf` の動的排他契約
//!
//! audio half への `&mut` は 2 経路からしか作られない:
//!
//! 1. **worker** — registry で entry を resolve した dispatch-critical
//!    section 内 (`DispatchCounter::enter`/`exit` で囲まれる)。
//! 2. **plugin-main** — その entry を registry から外し
//!    (`registry_remove`) `WorkerPool::quiesce` を済ませた *quiesced
//!    window* 内 (activate のバッファ再確保 / start・stop の gate 更新)。
//!
//! 両者は quiesce プロトコルで動的に直列化される (process_server.rs の
//! module docs 参照)。`AudioHalf::get` はこの契約を `unsafe fn` の
//! Safety 節として要求する。

use std::any::Any;
use std::cell::UnsafeCell;
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use anyhow::Result;

use common::model::ParamKey;
use common::plugin_format::PluginFormat;
use common::plugin_metadata::{NoteMetadata, TalkMetadata};
use common::protocol::{DeviceAddr, PluginParamInfo, RenderMode, TailLength};

use crate::builtin;
use crate::clap_plugin::ClapPlugin;
use crate::module_cache::ModuleCache;
use crate::process_watch::ProcessWatch;
use crate::vst3_plugin::Vst3Plugin;

/// One MIDI-style transition pushed into the next `process()` call.
///
/// `note_id` is the **stable per-note identifier** used to look up
/// `NoteMetadata` (= 歌詞 / phoneme) and per-note synthesis cache in
/// builtin plugins. CLAP / VST3 backends map it onto the formats' note-id
/// fields.
#[derive(Debug, Clone, Copy)]
pub enum NoteTransition {
    On { note_id: u32, key: u8, velocity: f64 },
    Off { note_id: u32, key: u8 },
    /// r.md #117: plugin がボイスを閉じた通知 (CLAP `CLAP_EVENT_NOTE_END`、 出力側のみ)。
    /// engine の per-note ボイス表がこれでノートを外す。 入力側には出さない。
    End { note_id: u32, key: u8 },
}

/// A note transition scheduled at a specific frame offset inside the next
/// process buffer.
#[derive(Debug, Clone, Copy)]
pub struct TimedNoteEvent {
    pub time: u32,
    pub event: NoteTransition,
}

/// Whether a [`TimedParamEvent`] carries an absolute value or a normalized
/// modulation offset (`docs/plan_modulation_routing_redesign.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParamEventKind {
    /// Absolute parameter value (automation / direct set).
    #[default]
    Value,
    /// Normalized (`-1..=1`) modulation offset. CLAP modulatable params get a
    /// non-destructive `clap_event_param_mod`; VST3 / non-modulatable params
    /// have it folded into the absolute value the host sends.
    Mod,
}

/// One plugin-parameter automation event. `time` is the buffer-relative
/// sample offset, `param_id` is CLAP `clap_id` / VST3 `ParamID` (both u32).
#[derive(Debug, Clone, Copy)]
pub struct TimedParamEvent {
    pub time: u32,
    pub param_id: u32,
    pub value: f64,
    pub kind: ParamEventKind,
    /// r.md #117: `Mod` の宛先ノート (`-1` = global)。 CLAP の per-note 変調対応 param だけが
    /// 使う (`clap_event_param_mod.note_id`、 key / channel / port は wildcard)。 VST3 は無視する
    /// (global のみ)。
    pub note_id: i32,
}

impl TimedParamEvent {
    /// global (ノート指定なし) の event。
    #[must_use]
    pub fn global(time: u32, param_id: u32, value: f64, kind: ParamEventKind) -> Self {
        Self { time, param_id, value, kind, note_id: -1 }
    }
}

/// PR4 sidechain: one aux input port worth of buffers handed to
/// [`AudioProcessorHalf::process`]. Stereo only.
#[derive(Clone, Copy)]
pub struct AuxInputBuf<'a> {
    /// Whether the audio engine wrote real audio into `l` / `r` this buffer.
    pub active: bool,
    pub l: &'a [f32],
    pub r: &'a [f32],
}

/// 内蔵シンセ FM4 が、鳴っている中身を画面へ返す先 (`None` = 返さない)。
pub type Fm4ViewOut = Option<(Arc<common::fm4_view::Fm4ViewBridge>, DeviceAddr)>;

/// Host callbacks plugins may trigger on *any* thread (usually the
/// plugin's GUI thread). Implementations must be `Send + Sync` and must
/// not block the caller — plugins often hold an internal lock across these.
///
/// v29: すべての callback は load 時に **安定 device id** を capture した
/// closure として `main.rs::make_callbacks(device)` が生成する。旧
/// `(track, index)` capture は削除 / 並べ替えで stale になり「別デバイスの
/// GUI を destroy する」class のバグ源だった。
#[derive(Clone)]
pub struct HostCallbacks {
    pub fm4_view: Fm4ViewOut,
    pub on_request_resize: Arc<dyn Fn(u32, u32) + Send + Sync>,
    pub on_closed: Arc<dyn Fn() + Send + Sync>,
    /// CLAP `clap_host_gui.request_show` / `request_hide`.
    pub on_request_show: Arc<dyn Fn() + Send + Sync>,
    pub on_request_hide: Arc<dyn Fn() + Send + Sync>,
    /// VST3 `IComponentHandler::restartComponent(flags)`.
    pub on_restart_component: Arc<dyn Fn(i32) + Send + Sync>,
    /// CLAP `clap_host.request_restart` — deactivate → activate の全 reinit
    /// 要求。plugin-main の quiesced-reinit 経路 (per-plugin cooldown 付き)
    /// へ配線される。
    pub on_request_restart: Arc<dyn Fn() + Send + Sync>,
    /// 作り直した instance に、直前の設定を全部は引き継げなかった (理由)。
    pub on_state_not_carried: Arc<dyn Fn(String) + Send + Sync>,
    /// CLAP `clap_host.request_callback` — plugin-main thread で
    /// [`LoadedPlugin::on_main_thread`] を 1 回呼ぶ要求 (JUCE 系の
    /// main-thread task 駆動)。
    pub on_request_callback: Arc<dyn Fn() + Send + Sync>,
    /// CLAP `clap_host_latency.changed` — latency 再 query +
    /// `PluginLatencyChanged` 再 emit の要求。
    pub on_latency_changed: Arc<dyn Fn() + Send + Sync>,
    /// CLAP `clap_host_params.rescan`: param の値か一覧の聞き直しの要求。
    pub on_params_rescan: Arc<dyn Fn(crate::host_notify::Rescan) + Send + Sync>,
    /// r.md #138: CLAP `clap_host_note_name.changed` / VST3
    /// `IUnitHandler::notifyProgramListChange` — 鍵盤の名前を取り直して
    /// `PluginKeyNames` を再送する要求。
    pub on_key_names_changed: Arc<dyn Fn() + Send + Sync>,
    /// VST3 only: plugin GUI param gesture begin (`beginEdit`).
    pub on_param_gesture_begin: Arc<dyn Fn(u32) + Send + Sync>,
    /// VST3 only: plugin GUI param value change (`performEdit`).
    pub on_param_value: Arc<dyn Fn(u32, f64) + Send + Sync>,
    /// VST3 only: plugin GUI param gesture end (`endEdit`).
    pub on_param_gesture_end: Arc<dyn Fn(u32) + Send + Sync>,
    /// builtin VOICEVOX の合成状態 + 進捗の報告。旧「第 2 の
    /// callback 登録機構」(`set_voicevox_status_reporter`) を廃止して
    /// ここに統合 (`docs/plan_arch_refactor.md` §6)。synth thread が任意
    /// スレッドから呼ぶ。payload は `common::protocol::VocalSynthProgress`
    /// (busy / 失敗種別 / 残フレーズ数 / クリップ帰属) で、**IPC の payload と同じ型**。
    pub on_vocal_synth_status:
        Arc<dyn Fn(common::protocol::VocalSynthProgress) + Send + Sync>,
    /// r.md #65: このインスタンスのエディタ**コンテナ窓の id** (X11 の Window id。`0` = 未 open)。
    ///
    /// **`on_request_resize` (非同期 channel) では VST3 の契約を満たせない**ので置く。
    /// `iplugview.h` の "Sizing of a view" は「`IPlugFrame::resizeView` の後、
    /// **同じコールスタックで** ホストが窓をリサイズして `IPlugView::onSize` を呼ぶ」
    /// と規定していて、次周回に回すと `getSize` が旧サイズを返し続ける。
    ///
    /// 書き込むのは `gui_set_parent` / `gui_destroy` の 1 対だけ (= 「今どの窓に
    /// attach しているか」がそのまま値になる = SSoT)。読むのは `Vst3PlugFrame` /
    /// CLAP `Host` の resize callback。窓の所有は plugin-main の `EditorWindow` のまま。
    pub editor_window_id: Arc<AtomicU64>,
    /// r.md #160: このインスタンスのエディタ窓が開いている間 (`gui_set_parent` 〜 `gui_destroy` の後始末の後)。
    /// plugin の「中身が変わった」をユーザーの変更とみなすかの判定 ([`Self::report_user_change`]) が読む。
    pub editor_session: crate::user_edit::EditorSession,
    /// r.md #160: `PluginEvent::PluginStateChanged` を送る。直に呼ばず [`Self::report_user_change`] を通す。
    pub on_state_changed: Arc<dyn Fn() + Send + Sync>,
}

/// [`LoadedPlugin::idle_rate`]。並びは速さの順 (`max` が全 instance の要求)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IdleRate {
    None,
    /// 見張り (数百 ms ごと)。
    Slow,
    /// UI の描画に追従する (十数 ms ごと)。
    Fast,
}

/// `canResize` / `can_resize` の問い合わせ結果**と、その根拠** (r.md #65)。
///
/// 生の戻り値を捨てて `bool` だけ返すと、ログには「false と判定した」しか残らず
/// **「プラグインが本当に不可と答えた」のか「そもそも問い合わせられなかった」のか**が
/// 区別できない。実際 Renoise Redux は REAPER では枠リサイズできるのに daw_01 では
/// `resizable=false` になっており、どちらなのかログから判定できなかった。
#[derive(Debug, Clone, Copy)]
pub struct ResizableProbe {
    /// ホストの判定 (窓スタイルに使う値)。
    pub verdict: bool,
    /// プラグインへ実際に問い合わせられたか。`false` = view / gui 拡張が無く
    /// 呼べていない (= `verdict` は「不可」ではなく「不明」の既定値)。
    pub queried: bool,
    /// 生の戻り値。VST3 は `tresult` (`kResultTrue == kResultOk == 0`)、
    /// CLAP は `bool` を `0` / `1` で入れる。`queried == false` なら無意味。
    pub raw: i32,
    /// **その format の仕様が、窓枠ドラッグを `verdict` の前提条件として
    /// 規定しているか。**
    ///
    /// 一次情報で 2 フォーマットの扱いが違う (2026-08-22 調査):
    /// - **CLAP は規定している** (`clap/ext/gui.h` L41-45):
    ///   *"Resizing the window (drag, if embedded): 1. **Only possible if**
    ///   clap_plugin_gui->can_resize() returns true"* → `true`
    /// - **VST3 は規定していない** (`iplugview.h` L102-124)。`canResize` が
    ///   `kResultTrue` のときホストがどうするかの**記述**があるだけで、
    ///   `kResultFalse` のときの禁止 (must not / shall not) はヘッダのどこにも無い。
    ///   同じ段落がホストに対して *"has to call IPlugView::onSize ()"* と義務語を
    ///   使い分けている以上、書かれていないのは未規定であって禁止ではない。
    ///   Steinberg 自身の適合性検査 (host-checker) も `canResize` は呼び出しの
    ///   有無を INFO ログするだけで、false の view をリサイズさせるホストを
    ///   エラーにしない → `false`
    pub drag_requires_verdict: bool,
}

impl ResizableProbe {
    /// 問い合わせられなかった (view / gui 拡張が無い)。
    /// 仕様の前提条件は保守的に「有り」として扱う (未知のときに枠を出さない)。
    pub const fn unavailable() -> Self {
        Self { verdict: false, queried: false, raw: 0, drag_requires_verdict: true }
    }
}

/// r.md #65: プラグインの申告と format の仕様から、**窓枠でのリサイズを許すか**を決める。
///
/// 方針をここ 1 箇所に閉じ込める。format ごとに答えが違うのは気分ではなく、
/// **一次情報の規範性が実際に違う**から ([`ResizableProbe::drag_requires_verdict`]):
///
/// - **CLAP**: ヘッダが「drag は `can_resize()` が true のときだけ可能」と前提条件を
///   明示している。申告を尊重する。
/// - **VST3**: 禁止規定が無い。Renoise Redux は `canResize()` に `kResultFalse` を
///   返すのに **REAPER では窓枠でリサイズでき UI も追従する** (ユーザーの実機確認)。
///   申告を尊重すると「ユーザーが実際にできるはずのことができない窓」になるので、
///   枠を出して `checkSizeConstraint` に丸めさせる (同 API が
///   *"if not adjust the rect to the allowed size"* とまさにその用途で規定されている)。
///
/// **これは多数派の選択ではない**: VST3 SDK の editorhost / JUCE / Ardour / ossia score は
/// いずれも申告を尊重して枠を出さない (Qtractor は枠を出すがプラグインへ伝えない、
/// Carla は `canResize` を見ない)。「枠を出して追従もさせる」OSS ホストは見つかっていない。
/// spec 違反ではないが慣習からは外れる選択で、`onSize` に追従しないプラグインでは
/// 枠だけ伸びて中身が残るリスクをホストが引き受ける。ユーザーの要件
/// (「Redux でリサイズしたい」/ 参照 DAW が REAPER) を優先した判断。
///
/// **申告値は捨てていない** — `ResizableProbe` はログに残るので、将来
/// 「VST3 でも申告を尊重する」設定を足すならこの関数だけを分岐させればよい。
#[must_use]
pub fn should_offer_resize_frame(probe: &ResizableProbe) -> bool {
    if probe.drag_requires_verdict {
        probe.verdict
    } else {
        true
    }
}

/// CLAP `clap_gui_resize_hints` 相当 (`clap/ext/gui.h` L91-103)。VST3 に対応 API は
/// 無いので `None` を返す。
///
/// `preserve_aspect_ratio` は **両軸ともリサイズ可のときだけ**意味を持ち、`false` の
/// ときは 2 つの ratio 値は未使用 (= 読んではいけない) — ヘッダのコメントどおり。
#[derive(Debug, Clone, Copy)]
pub struct ResizeHints {
    pub can_resize_horizontally: bool,
    pub can_resize_vertically: bool,
    pub preserve_aspect_ratio: bool,
    pub aspect_ratio_width: u32,
    pub aspect_ratio_height: u32,
}

/// エディタ窓が **同じコールスタックで** プラグインへ問い合わせる口
/// (r.md #65)。
///
/// なぜ必要か: ホスト起点 (ユーザーのドラッグ) もプラグイン起点 (`resizeView` /
/// `request_resize`) も、両フォーマットが **同期**のシーケンスを規定している
/// (`iplugview.h` "Sizing of a view" / `clap/ext/gui.h` L35-45)。窓の event を
/// channel 経由で plugin-main の次周回へ回すと live resize が 1 周期遅れる。
///
/// # 所有と生存
///
/// 実装は **borrowed な FFI ポインタしか持たない**。view / plugin instance の所有は
/// [`LoadedPlugin`] 側にあり (SSoT — `ComPtr` を二重に AddRef して窓の側にも
/// 持たせると `gui_destroy` の `removed()` と競合して UAF になる)。
/// `gui_destroy` は **先頭で** `alive` を落とす契約で、以後 [`Self::is_alive`] が
/// `false` を返し窓は一切 FFI を呼ばない。`pump_pending_messages` 由来の
/// nested dispatch で `gui_destroy` 実行中に窓のサイズ変更の event が再入しても、この 1 点で塞がる。
pub trait EditorSizer: Send {
    /// ユーザーのドラッグ矩形 (client px) を、プラグインが受け入れるサイズへ矯正する。
    /// VST3 `IPlugView::checkSizeConstraint` / CLAP `clap_plugin_gui.adjust_size`。
    /// 矯正できなければ入力をそのまま返す。**ホスト起点ドラッグ専用** —
    /// プラグイン起点の resize には掛けない (どちらのシーケンス図にも出てこない)。
    fn constrain_client_size(&self, w: u32, h: u32) -> (u32, u32);
    /// コンテナ窓の client がこの大きさになったことを知らせる (VST3 `onSize` / CLAP `set_size` / LV2 `ui:resize`)。
    /// 窓を直したら必ず呼ぶ。もう同じ大きさだから要らない、と言えるのは形式ごとの実装だけ (窓の側は
    /// プラグインの view の大きさを見ない — r.md #65)。
    fn notify_client_size(&self, w: u32, h: u32);
    /// ユーザーが窓枠でリサイズしてよいか (VST3 `canResize` / CLAP `can_resize`)。
    /// **生の戻り値ごと**返す ([`ResizableProbe`]) — 「false だった」ではなく
    /// 「なぜ false になったか」をログに残せるようにするため。
    fn can_resize(&self) -> ResizableProbe;
    /// CLAP `get_resize_hints` 相当。VST3 は `None`。
    fn resize_hints(&self) -> Option<ResizeHints>;
    /// `gui_destroy` 済みなら `false`。`false` の間は他のメソッドを呼んではいけない。
    fn is_alive(&self) -> bool;
}

impl HostCallbacks {
    pub fn noop() -> Self {
        Self {
            on_request_resize: Arc::new(|_, _| {}),
            on_closed: Arc::new(|| {}),
            on_request_show: Arc::new(|| {}),
            on_request_hide: Arc::new(|| {}),
            on_restart_component: Arc::new(|_| {}),
            on_request_restart: Arc::new(|| {}),
            on_state_not_carried: Arc::new(|_| {}),
            on_request_callback: Arc::new(|| {}),
            on_latency_changed: Arc::new(|| {}),
            on_params_rescan: Arc::new(|_| {}),
            on_key_names_changed: Arc::new(|| {}),
            on_param_gesture_begin: Arc::new(|_| {}),
            on_param_value: Arc::new(|_, _| {}),
            on_param_gesture_end: Arc::new(|_| {}),
            on_vocal_synth_status: Arc::new(|_| {}),
            editor_window_id: Arc::new(AtomicU64::new(0)),
            editor_session: crate::user_edit::EditorSession::default(),
            on_state_changed: Arc::new(|| {}),
            fm4_view: None,
        }
    }

    /// プラグイン起点のリサイズ (CLAP `request_resize` / VST3 `resizeView` / LV2 `ui:resize`) の共通部分 (r.md #65)。
    /// エディタ窓が開いていて plugin-main からの呼び出しなら **同じコールスタックで** 窓を直し、そうでなければ
    /// (GUI 未 open / 別スレッド) plugin-main の非同期経路 (`on_request_resize`) へ積む。再入の拒否
    /// (`Rejected`) は **積み直さない** — 「拒否」と伝えたリサイズが後から効くと、プラグインと窓が食い違う。
    /// 結果を各フォーマットの戻り値に写すのは呼び側。
    pub fn plugin_resize(&self, width: u32, height: u32) -> crate::editor_window::PluginResizeOutcome {
        let window = self.editor_window_id.load(std::sync::atomic::Ordering::Acquire);
        let outcome = crate::editor_window::plugin_requested_resize(window, width, height);
        if outcome == crate::editor_window::PluginResizeOutcome::NotApplicable {
            (self.on_request_resize)(width, height);
        }
        outcome
    }

    /// r.md #160: plugin が「中身が変わった」と報告した (`what` = どの口か。ログ用)。ユーザーの手による変更と
    /// みなせるときだけ daw_gui へ伝える (判定の正本は `crate::user_edit`)。RT 以外の thread から呼ぶ
    /// (RT の CLAP 出力 event は `ClapAudioHalf` が同じ判定を自分で読む)。
    pub fn report_user_change(&self, what: &'static str) {
        let sent = self.editor_session.should_report();
        tracing::debug!(what, sent, "plugin reported a state change");
        if sent {
            (self.on_state_changed)();
        }
    }
}

/// Per-buffer transport snapshot fed into [`AudioProcessorHalf::process`].
///
/// 曲の再生位置は `song_pos_beats` 一本 (= daw_audio が tempo automation を
/// 積分した累積拍位置)。r.md #87 以降はこれと別に**行の時間軸** (`row`) が
/// 載る — plugin が musical time として見るのはそちら。seconds / bar 表現は
/// [`crate::process_scaffold::TransportBlock`] がここから導出する。
#[derive(Debug, Clone, Copy)]
pub struct TransportContext {
    pub bpm: f32,
    pub sample_rate: u32,
    /// 累積拍位置 (= daw_audio が tempo automation を積分した真の song 位置)。
    pub song_pos_beats: f64,
    /// 同じ所の、曲の頭からのサンプル数 ([`common::process_data::ProcessData::song_pos_samples`])。
    pub song_pos_samples: i64,
    pub tsig_num: u16,
    pub tsig_denom: u16,
    pub is_playing: bool,
    pub is_looping: bool,
    pub loop_start_beats: f64,
    pub loop_end_beats: f64,
    /// r.md #87 (クリップランチャー): **この device が載っている行の時間軸**
    /// ([`common::process_data::RowTransport`])。ランチャーが行の主導権を
    /// 握っている間はセルの実効拍で、アレンジ主導の行では `song_pos_beats`
    /// と一致する (どちらも、この device に届く音の所のもの)。plugin へ渡す musical time はこちら
    /// ([`crate::process_scaffold::TransportBlock::derive`]) — `song_pos_beats`
    /// は「曲のどこか」を意味する用途のためにそのまま残してある。
    pub row: common::process_data::RowTransport,
    /// musical time を **曲全体の位置に固定**するか
    /// ([`crate::process_server::PluginEntry::transport_pinned_to_song`])。
    /// ARA を bind した instance だけ `true`。
    pub pin_to_song: bool,
}

impl TransportContext {
    /// Build from a `ProcessData` populated by daw_audio. `pin_to_song` comes
    /// from the registry entry (ARA-bound instances keep the song timeline).
    pub fn from_process_data(
        pd: &common::process_data::ProcessData,
        pin_to_song: bool,
    ) -> Self {
        Self {
            bpm: pd.bpm.max(1.0),
            sample_rate: pd.sample_rate.max(1),
            song_pos_beats: pd.song_pos_beats,
            song_pos_samples: pd.song_pos_samples,
            tsig_num: pd.tsig_num.max(1),
            tsig_denom: pd.tsig_denom.max(1),
            is_playing: pd.playing != 0,
            is_looping: pd.looping != 0,
            loop_start_beats: pd.loop_start_beats,
            loop_end_beats: pd.loop_end_beats,
            row: pd.row,
            pin_to_song,
        }
    }

    /// plugin へ渡す musical timeline (r.md #87)。
    ///
    /// 既定はこの device が載っている **行**の時間軸。セルを鳴らしている行は
    /// 位置もループも**セルの窓** — 位置だけ差し替えて曲のループ区間を名乗ると、
    /// plugin から見て「拍がループの外を回っている」不整合になる。
    /// アレンジ主導の行と停止した行は、曲の位置 + 曲のループ。
    ///
    /// ARA を bind した instance (`pin_to_song`) だけは常に曲の時間軸 — ARA の
    /// playback region は song 時間に固定で、行の拍を渡すと Melodyne が別の
    /// 位置を鳴らす (ARA のセル対応は未実装)。
    #[must_use]
    pub fn plugin_timeline(&self) -> PluginTimeline {
        if self.pin_to_song || self.row.is_arrangement() {
            return PluginTimeline {
                pos_beats: if self.pin_to_song { self.song_pos_beats } else { self.row.pos_beats },
                pos_samples: Some(self.song_pos_samples),
                loop_start_beats: self.loop_start_beats,
                loop_end_beats: self.loop_end_beats,
                is_looping: self.is_looping,
            };
        }
        PluginTimeline {
            pos_beats: self.row.pos_beats,
            pos_samples: None,
            loop_start_beats: self.row.loop_start_beats,
            loop_end_beats: self.row.loop_end_beats,
            // ワンショットのセルはループを名乗らない (窓が 0/0)。
            is_looping: self.row.has_loop(),
        }
    }
}

/// [`TransportContext::plugin_timeline`] の結果 — plugin へ実際に渡る
/// 「どの時間軸のどこを鳴らしているか」。
#[derive(Debug, Clone, Copy)]
pub struct PluginTimeline {
    pub pos_beats: f64,
    /// 時間軸の頭からのサンプル数。セルの行では `None` (engine が積み上げているのは曲の時刻だけなので、いまのテンポで拍から出す)。
    pub pos_samples: Option<i64>,
    pub loop_start_beats: f64,
    pub loop_end_beats: f64,
    /// user がループを有効にしているか (CLAP `IS_LOOPING` / VST3 `kCycleActive`
    /// の材料。区間が定義済みかは別途 `end > start` で判定する)。
    pub is_looping: bool,
}

// ====================================================================
// Audio half
// ====================================================================

/// Audio-thread half of a loaded plugin: **`process()` が触る状態の全て**
/// (入出力 planar buffer / event scratch / param cache / collected out
/// events)。worker registry にはこの trait object ([`AudioHalf`] 経由) を
/// 渡す。main half ([`LoadedPlugin`]) からは lifecycle hook (`on_activate`
/// / `on_deactivate` / `set_processing`) のみ、**quiesced window 内で**
/// 呼ばれる。
pub trait AudioProcessorHalf: Send + Any {
    /// Runs one buffer. `events` / `param_events` must be sorted by
    /// ascending `time` (CLAP requirement, also honoured for VST3).
    /// `false` = プラグインが処理に失敗したと答えた (CLAP の `CLAP_PROCESS_ERROR`。出力は使わない)。audio thread なので、
    /// 確保の要る `Err` にはしない。
    fn process(
        &mut self,
        frames: u32,
        events: &[TimedNoteEvent],
        param_events: &[TimedParamEvent],
        input_audio: &[&[f32]],
        aux_inputs: &[AuxInputBuf<'_>],
        transport: &TransportContext,
    ) -> Result<bool>;

    /// Planar output. `None` means "no such channel".
    fn output_buffer(&self, channel: usize) -> Option<&[f32]>;

    /// パラアウト: planar aux output (port 0 = main なので聞かれない). `None` = no such port / channel.
    fn aux_output_buffer(&self, _port: usize, _channel: usize) -> Option<&[f32]> {
        None
    }

    /// Moves MIDI-style events emitted during the previous `process()` into
    /// `out` (capacity-preserving drain).
    fn drain_out_notes_into(&mut self, out: &mut Vec<TimedNoteEvent>);

    /// 直前の `process()` が出した param の event。
    fn out_params(&self) -> OutParams<'_> {
        OutParams::default()
    }

    /// r.md #160: 直前の `process()` が出した値の event を、ユーザーが窓の中で変えたものと判定したか
    /// (読むと降りる。判定の正本は `crate::user_edit`)。値を audio thread から出すのは CLAP だけ。
    fn take_out_user_edit(&mut self) -> bool {
        false
    }

    /// [`Self::take_out_user_edit`] で読んだ判定を送れなかった (ring が満杯)。次の `process()` の後でもう一度
    /// 返す — 判定は「state の取り直しごとに 1 回」しか立たないので、落とすと未保存の印が立たない。
    fn retry_out_user_edit(&mut self) {}

    /// 溜めた音を捨てさせ、処理を止めたと伝える (audio thread)。次の `process()` が起こす。LV2 には、この口が無い。builtin は、
    /// 溜めた音のある物だけが持つ。
    fn rest(&mut self) {}

    /// [`Self::rest`] で休んでいる (処理を止めたとは、もう伝えてある)。
    fn resting(&self) -> bool {
        false
    }

    // --- lifecycle hooks (plugin-main thread, quiesced window のみ) ------

    /// (Re)allocate the process buffers for the new activation params.
    /// Called by the main half right after the format-level activate
    /// succeeded, inside a quiesced window.
    fn on_activate(&mut self, _sample_rate: f64, _max_frames: u32) {}

    /// Free / clear activation-scoped buffers. Quiesced window のみ。
    fn on_deactivate(&mut self) {}

    /// ARA に bind した instance の document に playback region が 1 つも無いか ([`crate::ara::is_idle`])。
    /// main half が activate のたびに渡す (region の増減は必ず deactivate → activate を通る)。Quiesced window のみ。
    ///
    /// `true` の間、`process()` は **plugin を呼ばずに無音を返す**。ARA の playback renderer の出力は
    /// 割り当てた region の音だけなので、region が無ければ無音で、呼んでも結果は同じ。呼ばない理由は
    /// Melodyne 5.4.2: region の無い document で再生中の `process()` を 1024 回呼ぶと 1025 回目から戻らない
    /// (buffer 長・レート・保存した状態に依らず再現。region が 1 つあれば起きない)。ほかの ARA host は
    /// region ごとに instance を作るので、この状態の instance を回すことがない。
    ///
    /// 呼ばない間にエディタ窓で動かした param は、`crate::unprocessed_edits` が停止中の `process()` を 1 回呼んで渡す。
    fn set_ara_idle(&mut self, _idle: bool) {}

    /// [`Self::set_ara_idle`] の今の値 (`process()` は plugin を呼ばない)。
    fn ara_idle(&self) -> bool {
        false
    }

    /// Mirror of the main half's processing gate (defensive check inside
    /// `process()`). Quiesced window のみ。
    fn set_processing(&mut self, _on: bool) {}
}

/// audio half から見た、処理の開始 / 停止の状態。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Processing {
    /// main half が始めていない・止めた。
    #[default]
    Stopped,
    Running,
    /// [`AudioProcessorHalf::rest`] で止めた。
    Resting,
}

impl From<bool> for Processing {
    fn from(on: bool) -> Self {
        if on { Self::Running } else { Self::Stopped }
    }
}

/// 1 回の `process()` が出した param の event。
#[derive(Clone, Copy, Default)]
pub struct OutParams<'a> {
    /// 掴まれた param。
    pub touches: &'a [u32],
    pub values: &'a [OutValue],
    /// 離された param。
    pub releases: &'a [u32],
}

#[derive(Clone, Copy)]
pub struct OutValue {
    pub id: u32,
    pub value: f64,
    /// 読み取り専用 (メーター)。次の値がすぐ来るので、落としても聞き直さない。
    pub meter: bool,
}

/// [`AudioHalf::lost`]。
const NOTHING_LOST: u8 = 0;
const LOST: u8 = 1;
const LOST_TOLD: u8 = 2;

/// Shared cell that owns the [`AudioProcessorHalf`] allocation. The worker
/// registry and the main half ([`LoadedPlugin::audio_half`]) each hold an
/// `Arc`; the allocation therefore outlives any stale registry snapshot
/// (no dangling `Box` reads), while *access* is serialized dynamically by
/// the quiesce protocol (module docs).
pub struct AudioHalf {
    inner: UnsafeCell<Box<dyn AudioProcessorHalf>>,
    /// worker が処理させ始めた回数 + 処理させ終えた回数 (奇数 = いま処理している)。
    blocks: AtomicU64,
    watch: Arc<ProcessWatch>,
    /// param の値を daw_gui へ送り切れなかったか、それを plugin-main に知らせたか。
    lost: AtomicU8,
}

// SAFETY: the inner Box is only dereferenced through `get()`, whose
// contract requires dynamically exclusive access (registry dispatch window
// XOR quiesced window). `dyn AudioProcessorHalf` is `Send`.
unsafe impl Send for AudioHalf {}
unsafe impl Sync for AudioHalf {}

impl AudioHalf {
    pub fn new(inner: Box<dyn AudioProcessorHalf>) -> Arc<Self> {
        Self::watched(inner, Arc::default())
    }

    /// `watch` を run loop の登録と分け合う instance。
    pub fn watched(inner: Box<dyn AudioProcessorHalf>, watch: Arc<ProcessWatch>) -> Arc<Self> {
        Arc::new(Self {
            inner: UnsafeCell::new(inner),
            blocks: AtomicU64::new(0),
            watch,
            lost: AtomicU8::new(NOTHING_LOST),
        })
    }

    /// `process()` から戻っているか。
    pub fn watch(&self) -> &Arc<ProcessWatch> {
        &self.watch
    }

    /// worker が 1 block の処理を始める直前と、終えた直後に呼ぶ。
    pub fn count_block(&self) {
        self.blocks.fetch_add(1, Ordering::Release);
    }

    pub fn blocks(&self) -> u64 {
        self.blocks.load(Ordering::Acquire)
    }

    /// 値を送り切れなかった (worker)。`tell` = 知らせを送り、送れたかを返す。知らせは、聞き直すまで 1 つだけ。
    pub fn report_lost_values(&self, lost: bool, tell: impl FnOnce() -> bool) {
        if lost {
            let _ = self.lost.compare_exchange(NOTHING_LOST, LOST, Ordering::AcqRel, Ordering::Relaxed);
        }
        if self.lost.load(Ordering::Relaxed) == LOST && tell() {
            self.lost.store(LOST_TOLD, Ordering::Release);
        }
    }

    /// これから値を聞き直す (plugin-main)。
    pub fn forget_lost_values(&self) {
        self.lost.store(NOTHING_LOST, Ordering::Release);
    }

    /// # Safety
    ///
    /// The caller must hold dynamically exclusive access per the module-doc
    /// contract: either (a) a worker inside its dispatch-critical section
    /// with this entry resolved from the *current* registry snapshot, or
    /// (b) the plugin-main thread inside a quiesced window (entry removed
    /// from the registry + `WorkerPool::quiesce` completed) or before the
    /// entry was ever published.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get(&self) -> &mut (dyn AudioProcessorHalf + 'static) {
        unsafe { &mut **self.inner.get() }
    }

    /// main half が、自分の作った audio half を元の型で取る。
    ///
    /// # Safety
    ///
    /// [`Self::get`] と同じ。
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get_as<T: AudioProcessorHalf>(&self) -> &mut T {
        let half: &mut dyn Any = unsafe { self.get() };
        half.downcast_mut().expect("自分の作った audio half")
    }
}

// ====================================================================
// VOICEVOX capability (docs/plan_arch_refactor.md §6)
// ====================================================================

/// Vocal-synthesis capability implemented by builtin VOICEVOX. External
/// CLAP / VST3 plugins have no equivalent concept, so the capability is an
/// opt-in downcast ([`LoadedPlugin::as_vocal_synth`]) instead of a set of
/// default-no-op methods on every plugin.
pub trait VocalSynth {
    /// Per-note metadata flush (歌詞 + talk + 塊の長さ)。plugin-main thread から、
    /// GUI 側で歌詞 / phoneme が編集されるたびに呼ばれる。
    ///
    /// `chunk_secs` は `/sing_frame_audio_query` 1 回にまとめる長さ (秒)。
    /// **合成結果を変える入力**なので、フレーズ WAV のキャッシュキーにも混ざる。
    fn set_note_metadata(
        &mut self,
        bpm: f32,
        chunk_secs: f32,
        entries: &[NoteMetadata],
        talk: &[TalkMetadata],
    );

    /// 再生ヘッド優先ヒント。再生位置に近いフレーズから合成させる。
    /// **再合成はトリガしない** (順序だけを変える)。
    fn set_priority_beats(&mut self, playhead_beats: f64);

    /// 鍵盤プレビュー (`note_id == NOTE_ID_PREVIEW` の note-on) が鳴らす `key` の 1 音を、歌手 `singer_id`
    /// (`0` = 既定) で用意する。既に持っていれば合成しない。歌の合成 (世代・進捗) には関わらない。
    fn prepare_key_preview(&mut self, key: u8, singer_id: u32);

    /// bounce / 書き出し前の合成完了待ち (`PrepareVocalSynth`) が見るもの。
    fn synth_progress(&self) -> SynthProgress;
}

/// いま頼まれている歌が、どこまで描けたか。
pub struct SynthProgress {
    /// 最後に渡された入力の世代。
    pub target: u64,
    /// 描き終えた世代。plugin が降りると消える (続きを描く人はもう居ない)。
    pub done: Weak<AtomicU64>,
    /// エンジンが計算に答えた数で、全トラックの合計 (エンジンは 1 本ずつしか計算しない。ほかのトラックの番が
    /// 進んでいる間は、自分の番を待っているだけ)。
    pub heartbeat: Arc<AtomicU64>,
}

/// `process()` に渡しうる一番短いブロック。曲のループの端・count-in の終わり・書き出しの最後の端数では、デバイスの 1 回より
/// 短く割る。
pub const MIN_BLOCK_FRAMES: u32 = 1;

/// 合成完了待ちの「停滞」判定 (r.md #75)。計算は一番重いクエリでも 1 本 3〜6 秒 (0.27、モデルを
/// 読み込む 1 本目は約 10 秒) なので、60 秒間 1 本も答えが来なければ、エンジンが止まっている。
/// **総時間では打ち切らない** (5 分の曲の初回合成は実測 30 秒を超える)。
const SYNTH_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// `progress` の世代まで描き終えるのを別スレッドで待ち、`VocalSynthReady` を `emit` へ渡す。**heartbeat が動いている
/// 間は打ち切らない** (総時間で切ると長い曲の途中で諦める)。
///
/// 戻り値は **スレッドを起こせたか**。`false` なら呼び出し側がすぐ返事をすること (待ち手が居ないまま bounce /
/// 書き出しを止めない)。
pub fn spawn_vocal_synth_wait(
    device: DeviceAddr,
    request: u64,
    progress: SynthProgress,
    emit: impl FnOnce(common::protocol::PluginEvent) + Send + 'static,
) -> bool {
    let wait = move || {
        let mut last = None;
        let mut since = std::time::Instant::now();
        loop {
            let Some(done) = progress.done.upgrade().map(|d| d.load(Ordering::SeqCst)) else { return false };
            if done >= progress.target {
                return true;
            }
            let now = Some((done, progress.heartbeat.load(Ordering::SeqCst)));
            if now != last {
                (last, since) = (now, std::time::Instant::now());
            } else if since.elapsed() > SYNTH_STALL_TIMEOUT {
                tracing::warn!(?device, target = progress.target, done, "vocal synth が 60 秒進捗しないため待機を打ち切る");
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    std::thread::Builder::new()
        .name("voicevox-bounce-synth-wait".into())
        .spawn(move || emit(common::protocol::PluginEvent::VocalSynthReady { device, request, finished: wait() }))
        .is_ok()
}

// ====================================================================
// Main half
// ====================================================================

/// The host-side main-thread handle to a loaded plugin. Lives on the
/// plugin-main thread. The audio thread never touches this object — it
/// works on the separate [`AudioProcessorHalf`] obtained at publish time
/// via [`Self::audio_half`].
pub trait LoadedPlugin: Send {
    fn id(&self) -> &str;
    fn name(&self) -> &str;

    /// The audio half backing this instance (Arc clone). Published into the
    /// worker registry; also used by the main half's own lifecycle hooks.
    fn audio_half(&self) -> Arc<AudioHalf>;

    // --- lifecycle (plugin-main thread; quiesced window when live) -------
    fn activate(&mut self, sample_rate: f64, min_frames: u32, max_frames: u32) -> Result<()>;
    fn deactivate(&mut self);
    fn start_processing(&mut self) -> Result<()>;
    fn stop_processing(&mut self);

    /// `process()` から戻らないので手放す直前。この instance だけの run loop の登録を捨てる。
    fn abandon(&mut self) {}

    /// Clear the plugin's audio processing state (tails / voices) without
    /// touching parameters. CLAP forwards to `clap_plugin.reset()`; others
    /// default no-op. Quiesced window のみ。
    fn reset(&mut self) {}

    /// CLAP `clap_plugin.on_main_thread()` — plugin が `request_callback`
    /// で予約した main-thread task を 1 回実行する。他 format は no-op。
    fn on_main_thread(&mut self) {}

    /// plugin-main の周期の仕事 ([`Self::idle`]) をどの速さで要るか (plugin-main の host timer が、全 instance の
    /// 最も速い要求に合わせて回る — `crate::os_loop`)。規格がホストに周期の呼び出しを求めるもの (LV2 の
    /// `ui:idleInterface`) と、通知の口が無い値の見張り (LV2 の latency ポート)、発音側の値を画面側へ返す仕事
    /// (VST3、エディタが開いている間だけ) のため。CLAP は通知・登録の口があるので要らない (既定)。
    fn idle_rate(&self) -> IdleRate {
        IdleRate::None
    }

    /// plugin-main の周期の仕事 ([`Self::idle_rate`] が `None` でない間)。
    fn idle(&mut self) {}

    // --- render-mode hint -------------------------------------------------
    /// 書き出し中かを伝える。戻り値 = 伝え切るには activate し直しが要る (VST3 は `setupProcessing` で伝える)。
    fn set_render_mode(&mut self, mode: RenderMode) -> bool;

    /// PDC: query the plugin's reported processing latency in samples.
    /// Requires the plugin to be active.
    fn query_latency(&mut self) -> u32;

    /// 入力が止んだ後に音が続く長さ。active のときに聞く。
    fn query_tail(&self) -> TailLength {
        TailLength::Unknown
    }

    /// Enumerate every parameter the plugin exposes (plugin-main thread).
    /// r.md #138: 鍵盤ごとの名前 ([`crate::key_names::normalize`] で整えたもの)。
    /// 申告しない plugin は空。[main-thread]
    fn key_names(&self) -> Vec<common::protocol::KeyName> {
        Vec::new()
    }

    fn enumerate_params(&self) -> Vec<PluginParamInfo> {
        Vec::new()
    }

    /// `value` を人が読む文字に ([`crate::param_text`])。[main-thread]
    fn param_text(&self, _id: u32, _value: f64) -> Option<String> {
        None
    }

    /// [`Self::param_text`] の逆。読めなければ `None`。[main-thread]
    fn param_from_text(&self, _id: u32, _text: &str) -> Option<f64> {
        None
    }

    /// 曲に保存する、param の番号と名前の対応 (`PluginInstance::param_keys`)。番号の変わらない形式では空。[main-thread]
    fn param_keys(&self) -> Vec<ParamKey> {
        Vec::new()
    }

    /// 保存した対応 ([`Self::param_keys`]) で、param の番号を決め直す。worker に渡す前に呼ぶ。[main-thread]
    fn restore_param_keys(&mut self, _keys: &[ParamKey]) {}

    /// 変調を畳む表が、一覧 `params` に合っているか (id と、畳み方に関わる項目)。[main-thread]
    fn param_table_fits(&self, _params: &[PluginParamInfo]) -> bool {
        true
    }

    /// 変調を畳む表を `params` に合わせる。残る param の基準値と、掛かっている変調は引き継ぐ。Quiesced window のみ。
    fn refit_param_table(&mut self, _params: &[PluginParamInfo]) {}

    /// 全 param の今の値を聞き直す (変調を畳む前、[`PluginParamInfo`] と同じ単位)。変調を畳む基準値もこれに合わせる。
    /// 値を Song が持つ内蔵の plugin は空。[main-thread]
    fn ask_param_values(&self) -> Vec<(u32, f64)> {
        Vec::new()
    }

    // --- persistence (plugin-main thread) --------------------------------
    /// r.md #160: エディタ窓へ届いた最後の入力の印 (`user_edit::EditorSession::touch`)。
    /// 窓を持たない plugin は 0 のまま。
    fn editor_touch(&self) -> u64 {
        0
    }

    /// 窓での編集が、次の `process()` を待っているか。`Some` = それを渡すのに要る frame 数 (`crate::unprocessed_edits` が
    /// 処理の並びに居ない plugin に使う)。
    fn unprocessed_edits(&self) -> Option<u32> {
        None
    }

    /// ユーザーがエディタの窓で param を掴んでいるか (activate し直すと、その印が消える)。
    fn holds_param(&self) -> bool {
        false
    }

    /// [`Self::unprocessed_edits`] のうち、別スレッドの仕事 (LV2 の worker) が終わるのを待っている物か。block の数では
    /// 終わらない。
    fn edits_wait_for_worker(&self) -> bool {
        false
    }

    /// 頼み続ける plugin でも、これだけの block を処理すれば、その前の編集は受け取り終えている。1 回目は、編集の前に始まって
    /// いた block かもしれない。
    fn blocks_to_take_edits(&self) -> u64 {
        2
    }

    fn state_save(&self) -> Result<Option<Vec<u8>>>;
    /// [`Self::state_save`] と、一部だけ取れたときの理由。
    fn state_save_partial(&self) -> Result<(Option<Vec<u8>>, Option<String>)> {
        Ok((self.state_save()?, None))
    }
    fn state_load(&mut self, data: &[u8]) -> Result<()>;
    /// 自分のプリセットを読み込む。`activate` の前に呼ぶ。
    fn load_preset(&mut self, _preset: &common::plugin_preset::PresetAddr) -> Result<()> {
        anyhow::bail!("this plugin has no presets")
    }
    /// 画面側だけが持つ設定 (`PluginInstance::controller_state`)。空 = 無い。`None` = 取れなかった (理由は
    /// ログ。音は変わらない) か、画面側が別になっていない plugin。
    fn controller_state_save(&self) -> Option<Vec<u8>> {
        None
    }
    /// [`Self::state_load`] の後に呼ぶ。
    fn controller_state_load(&mut self, _data: &[u8]) {}

    /// パラアウト: how many parallel-out ports this plugin declared.
    fn aux_output_port_count(&self) -> usize {
        0
    }

    /// r.md #110: how many `is_main=false` audio input ports (= sidechain 候補)
    /// this plugin declared.
    fn aux_input_port_count(&self) -> usize {
        0
    }

    /// 読み込んだ instance が実際に持つ port 構成 (note / audio の入出力)。`SlotPluginLoaded` で
    /// daw_gui へ報告し、プロジェクトに保存された写しより優先させる (写しは、port の調べが
    /// 失敗していた頃の値で固まることがある)。`None` は「instance からは分からない」で、
    /// 保存された写しと plugin DB の解決に任せる (builtin は code が SSoT なのでこちら)。
    fn port_config(&self) -> Option<common::port_config::PortConfig> {
        None
    }

    /// つながっているサイドチェインの口 (bit n = n 番目)。次の activate から効く。戻り値 = いま動いている入力と違うので、
    /// 動かし直しが要る。つながっていない入力を止める形式 (VST3) だけが使う。
    fn set_wired_inputs(&mut self, _wired: u8) -> bool {
        false
    }

    /// daw_gui へ報告する、いまの口。
    fn ports(&self) -> common::port_config::PluginPorts {
        common::port_config::PluginPorts {
            aux_output_count: u8::try_from(self.aux_output_port_count()).unwrap_or(u8::MAX),
            aux_input_count: u8::try_from(self.aux_input_port_count()).unwrap_or(u8::MAX),
            config: self.port_config(),
        }
    }

    /// VOICEVOX capability downcast. Default `None` (external plugins).
    fn as_vocal_synth(&mut self) -> Option<&mut dyn VocalSynth> {
        None
    }

    // --- ARA (r.md #5) ----------------------------------------------------
    /// If ARA-capable, create the document controller and bind the instance
    /// (before the first activate / state load / GUI, per ARA spec).
    fn bind_ara_if_capable(&mut self) -> Result<bool> {
        Ok(false)
    }

    /// Update the bound ARA document to expose `edit.clips` (deactivate →
    /// set_clips (graph diff + restore into the created objects) → reactivate は
    /// [`crate::ara::run_setup_ara`] に一本化)。 戻り値 = destroy した modification の状態、
    /// ARA 非対応なら `None`。
    fn setup_ara(&mut self, _edit: crate::ara::AraEdit<'_>) -> Option<crate::ara::session::Retired> {
        None
    }

    /// This instance's live ARA session, if any (read by the host to copy states between documents).
    fn ara_session(&self) -> Option<&crate::ara::session::AraSession> {
        None
    }

    /// Update only the placement / stretch of existing ARA regions
    /// (safe while rendering — no deactivate).
    fn update_ara_regions(&self, regions: &[common::protocol::AraRegionUpdate]) {
        if let Some(session) = self.ara_session() {
            session.update_regions(regions);
        }
    }

    /// Tear down this instance's ARA session, if any.
    fn clear_ara(&mut self) {}

    /// Drive the bound ARA document's deferred work / analysis
    /// (plugin-main timer).
    fn notify_ara_model_updates(&self) {
        if let Some(session) = self.ara_session() {
            session.notify_model_updates();
        }
    }

    /// Whether this instance currently holds a live ARA session.
    fn has_ara_session(&self) -> bool {
        self.ara_session().is_some()
    }

    /// 届く音やノートではなく、曲の位置から自分で音を作るか (`PluginEvent::PluginLatencyChanged::from_song`)。
    fn plays_from_song(&self) -> bool {
        self.has_ara_session()
    }

    /// Serialise this instance's ARA edit state (with its table of contents) for project save.
    fn store_ara_archive(&self) -> Option<common::protocol::AraArchive> {
        self.ara_session().and_then(crate::ara::session::AraSession::store_archive)
    }

    // --- embedded GUI (plugin-main thread) --------------------------
    fn gui_is_embed_supported(&self) -> bool;
    fn gui_create_embedded(&mut self) -> Result<()>;
    fn gui_get_size(&self) -> Option<(u32, u32)>;
    fn gui_set_scale(&mut self, scale: f64) -> Result<bool>;
    fn gui_set_parent(&mut self, window: u64) -> Result<()>;
    fn gui_show(&mut self) -> Result<bool>;
    fn gui_hide(&self) -> Result<()>;
    fn gui_destroy(&mut self);
    /// r.md #65: エディタ窓がサイズ交渉に使う借用ハンドル
    /// ([`EditorSizer`])。`gui_create_embedded` 済みでないと `None`。
    /// builtin / VOICEVOX は GUI を持たないので常に `None`。
    ///
    /// 旧 `gui_can_resize` / `gui_set_size` はここへ吸収した: 「サイズ交渉」の
    /// FFI 面が trait と窓の処理の 2 箇所に割れていると、ホスト起点とプラグイン
    /// 起点で別々の実装が育つ (実際に `checkSizeConstraint` を掛ける / 掛けないが
    /// 食い違っていた)。
    fn gui_sizer(&self) -> Option<Box<dyn EditorSizer>> {
        None
    }
}

/// Loads a plugin at `path` using the backend selected by `format`.
/// `plugin_id` narrows to a specific descriptor inside a multi-plugin
/// library; empty means "pick the first descriptor".
///
/// `audio` は読み込む時点の session の形式。LV2 は instantiate にこれが要る (`lv2.h` `instantiate` の
/// `sample_rate`、`buf-size.ttl` の block 長の option)。CLAP / VST3 は activate で受け取るので見ない。
///
/// `modules` は **パス単位で 1 つ** のモジュール (`dlopen` + entry + factory) を
/// 持つ cache。同じプラグインを N 本立てても DSO を読み直さない
/// ([`crate::module_cache`] の module doc に一次情報と理由)。
pub fn load_plugin(
    modules: &mut ModuleCache,
    format: PluginFormat,
    path: &Path,
    plugin_id: &str,
    audio: LoadAudioFormat,
    callbacks: HostCallbacks,
) -> Result<Box<dyn LoadedPlugin>> {
    match format {
        PluginFormat::Clap => {
            let module = modules.clap(path)?;
            let plugin = ClapPlugin::load(module, path, plugin_id, callbacks)?;
            Ok(Box::new(plugin) as Box<dyn LoadedPlugin>)
        }
        PluginFormat::Vst3 => {
            let module = modules.vst3(path)?;
            let plugin = Vst3Plugin::load(module, path, plugin_id, callbacks)?;
            Ok(Box::new(plugin) as Box<dyn LoadedPlugin>)
        }
        PluginFormat::Builtin => {
            // `path` here is a `builtin://...` URI. `plugin_id` is unused —
            // the URI itself is the descriptor id.
            let _ = plugin_id;
            let uri = path.to_string_lossy();
            builtin::load_builtin(&uri, callbacks)
        }
        PluginFormat::Lv2 => {
            let world = modules.lv2_world()?;
            let plugin = crate::lv2::Lv2Plugin::load(world, path, plugin_id, audio, callbacks)?;
            Ok(Box::new(plugin) as Box<dyn LoadedPlugin>)
        }
    }
}

/// [`load_plugin`] の `audio` (読み込む時点の session の形式)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadAudioFormat {
    pub sample_rate: f64,
    pub max_frames: u32,
}

#[cfg(test)]
mod resize_frame_policy_tests {
    use super::{ResizableProbe, should_offer_resize_frame};

    /// r.md #65: **format ごとに一次情報の規範性が違う**ので、方針も分かれる。
    /// このテストはその判断そのものを固定する (将来変えるなら意識的に更新される)。
    #[test]
    fn frame_policy_follows_each_formats_spec() {
        let vst3 = |verdict| ResizableProbe {
            verdict,
            queried: true,
            raw: 0,
            drag_requires_verdict: false,
        };
        let clap = |verdict| ResizableProbe {
            verdict,
            queried: true,
            raw: 0,
            drag_requires_verdict: true,
        };

        // VST3: 禁止規定が無いので、申告が false でも枠を出す
        // (Renoise Redux は canResize=false なのに REAPER で枠リサイズできる)。
        assert!(should_offer_resize_frame(&vst3(true)));
        assert!(
            should_offer_resize_frame(&vst3(false)),
            "VST3 は canResize=false でも枠を出す (iplugview.h に禁止規定が無い)"
        );

        // CLAP: gui.h が「drag は can_resize()==true のときだけ可能」と
        // **前提条件として**規定しているので申告を尊重する。
        assert!(should_offer_resize_frame(&clap(true)));
        assert!(
            !should_offer_resize_frame(&clap(false)),
            "CLAP は can_resize()==false なら枠を出さない (gui.h L41-45 が前提条件を明示)"
        );

        // 問い合わせられなかったときは保守的に枠を出さない。
        assert!(!should_offer_resize_frame(&ResizableProbe::unavailable()));
    }
}
