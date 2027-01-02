//! S3b-1: AppData の state group 分割 (docs/plan_arch_refactor.md §7.5)。
//!
//! AppData は 9 つの group struct の合成になった。 フィールドの帰属は
//! 「undo 対象か / 発火元は何か」 で判断する (§7.5 の表)。 group struct は
//! 純データ (メソッドは AppData 側 / SongDoc のみ振る舞いを持つ)。
//! ※ プロジェクトタブ (76837672) 以降は、タブごとの group を `cur: ProjectState` (`project.rs`) に
//! まとめ、他のタブは `tabs` に parked する (`docs/plan_project_tabs.md` §5.1)。今の構成は下の
//! `AppData` の定義を見る。

pub mod loudness;
/// `docs/plan_project_tabs.md`: タブ (= プロジェクト) ごとの状態と、タブの集合。
pub mod project;
pub mod tabs;
pub mod song_doc;
pub mod plugin_edits;
/// r.md #129: Song の device node の id → 位置の索引 (所有者は `SongDoc`)。
pub mod node_index;
/// r.md #129: plugin host が送る param 表 (世代つき、所有者は `ProjectIpc`)。
pub mod plugin_params;
/// plugin の返す、param の値の文字の控え (所有者は `PluginParamTable`)。
pub mod param_texts;
pub mod browser;
pub mod transport;
pub mod live_readouts;
pub mod selection;
pub mod ipc;
pub mod voicevox;
pub mod media;
pub mod cell_take;
pub mod recording;
pub mod ui_prefs;
pub mod fm4_preset;
pub mod track_preset;
pub mod ui_ephemeral;
pub mod editor_panel;
pub mod file_dialog;
pub mod activity;
/// r.md #87: クリップランチャーの session-only な UI 状態。
pub mod launcher_ui;
pub mod sampler;
pub mod midi_capture;
/// Sampler / MIDI Capture 共通のスイープ表示の時間軸写像。
pub mod ring_axis;
/// r.md #113: 仮想鍵盤ウィンドウの session-only な状態。
pub mod virtual_keyboard;
/// r.md #156: オーディオデバイスの設定 / 一覧 / 開いているデバイス。
pub mod audio_device;
/// MIDI 機器 (入力デバイスの ON/OFF / コントローラー)。
pub mod midi_devices;
/// 押したままのもの (鍵盤 / パッド / ▶) の離しを、押したときのタブへ届ける。
pub mod held_press;
/// カメラのショットを当てている間に退避しておく元の見方。
pub mod camera;
/// r.md #157: コードトラックの帯の表示状態とポップアップ。
pub mod chord_band;
/// r.md #157: コードの試聴 / voicing / 検出 / 録音の、タブごとの状態。
pub mod chord_tools;
/// r.md #158: トラックインスペクタの帯と「詳細」の開閉状態。
pub mod inspector_view;
/// r.md #165: プロジェクトを開いたときに読み込めなかったものの記録。
pub mod load_report;

pub use loudness::{LoudnessPhase, LoudnessState};
pub use project::{
    InlineRename, PendingLoad, ProjectEphemeral, ProjectIpc, ProjectState, SentTrack, ProjectView, ProjectVoicevox, RenameSurface, RenameTarget,
    SoloTap, SungMetadata,
};
pub use tabs::Tabs;
pub use song_doc::{EditScope, GestureOwner, HistoryJump, SongDoc, StreamGesture};
pub use plugin_params::PluginParamTable;
pub use activity::ActivityState;
pub use transport::{PendingRender, PlayFrom, PlayRequest, TransportState};
pub use selection::{PianorollOpened, RangeEnd, SelectionState};
pub use ipc::{DeviceParamKey, IpcState};
pub use voicevox::VoicevoxState;
pub use media::MediaState;
pub use recording::{
    DragAuditionState, HeldPreview, NoteDragAudition, ParamSurface, RecordedRow, RecordingState, UnwrittenTake, StepRun,
};
pub use ui_prefs::{SettingsCategory, UiPrefs};
pub use ui_ephemeral::{ModRackHover, ScrubGesture, UiEphemeral};
pub use launcher_ui::{LauncherFocus, LauncherUiState};
pub use sampler::SamplerState;
pub use midi_capture::MidiCaptureState;
pub use virtual_keyboard::{HeldKey, VirtualKeyboardState};
pub use audio_device::AudioDeviceState;
pub use midi_devices::{HeldMidi, MidiState};
pub use held_press::HeldPress;
pub use load_report::{LoadReport, PluginProblem};

/// GUI プロセスの全アプリ状態 (composition of state groups)。
pub struct AppData {
    /// **いま見えているタブ** (`docs/plan_project_tabs.md` §5.1)。Song 文書 / transport /
    /// 選択 / view / 子プロセス帳簿など、タブごとに独立なものは全部ここ。他のタブは
    /// `tabs` に parked していて、`with_project` が一時的に `cur` へ swap する。
    pub cur: ProjectState,
    /// タブの集合 (parked な `ProjectState` + 表示順 + 採番)。
    pub tabs: Tabs,
    /// 子プロセス IPC (tx / supervisor / plugin DB / metrics)。タブごとの帳簿は `cur.pipc`。
    pub ipc: IpcState,
    /// VOICEVOX engine (singers / spawn)。タブごとの合成状態は `cur.pvv`。
    pub voicevox: VoicevoxState,
    /// アプリ設定 (app_config.json) / recent / app_dirs。タブごとの view は `cur.view`。
    pub ui_prefs: UiPrefs,
    /// アプリ全体の一時 UI 状態 (picker / modal / status)。タブごとの hover 等は `cur.peph`。
    pub ui_ephemeral: UiEphemeral,
    /// r.md #49: アプリの窓がアクティブか (省電力判定の材料)。
    pub activity: ActivityState,
    /// r.md #61: 終了シーケンス。全終了経路 (✕ / Alt+F4 / File > 終了 /
    /// Ctrl+Q / smoke test / OS のセッション終了) がここに合流し、子プロセスの
    /// graceful teardown を有界に待ってから `event_loop.exit()` する。
    pub shutdown: crate::shutdown::ShutdownState,
    /// 処理中の `handle_event` の入れ子の深さ (handler の中からの event と、別のタブへの配送を含む)。
    pub event_depth: u32,
    /// r.md #50: テレメトリスレッドの `MasterAnalyzer` へ渡す設定とリセット要求。
    /// UI スレッドが書き、解析スレッドが 1 ティック 1 回読む唯一の口
    /// (逆向きは `AppEvent::MasterMeterTick`)。
    pub meter_control: std::sync::Arc<std::sync::Mutex<crate::master_meter::settings::MeterControl>>,
    /// r.md #48: いま有効なテーマ (汎用パレット + DAW 固有トークン) の **SSoT**。
    /// view は `app.theme.core.<token>` / `app.theme.daw.<token>` で色を読む。
    /// `theme.core` は `UiHost` が持つ実体と同じ `Arc` で、runner が毎フレーム
    /// `UiHost::set_palette` に流し込む (変化していたら描画キャッシュを捨てる)。
    /// 選択中の id は `theme.id` が持つので別フィールドに複製しない。
    pub theme: crate::theme::Theme,
    /// Global Sampler (`docs/plan_global_sampler.md`): 常時録音リングの GUI 側状態。
    pub sampler: SamplerState,
    /// MIDI Capture: MIDI 入力の常時捕捉。
    pub midi_capture: MidiCaptureState,
    /// r.md #113: 仮想鍵盤ウィンドウ (開閉 / 押している鍵)。 session-only。
    pub virtual_keyboard: VirtualKeyboardState,
    /// r.md #156: オーディオデバイス (開きたい設定 / 一覧 / 実際に開いているデバイス)。
    pub audio_device: AudioDeviceState,
    /// MIDI 機器 (入力デバイスの ON/OFF / コントローラー、`docs/plan_midi_devices_launchpad.md`)。
    pub midi: MidiState,
}

impl AppData {
    /// いま handler が向いているタブ (= `cur`) の住所。project 宛 IPC command は
    /// 必ずこれを載せる (`docs/plan_project_tabs.md` §1.1)。
    #[must_use]
    pub fn pk(&self) -> common::protocol::ProjectKey {
        self.cur.key
    }

    /// `cur` がいま応答を待っている `RequestAllStates` の番号。待っていなければ `0` (どの要求にも振らない
    /// 番号 = その番号の応答は捨てられる)。integration test が plugin host の応答を模すのに使う。
    #[must_use]
    pub fn awaited_state_request(&self) -> u64 {
        self.cur.pipc.awaited_state_request.unwrap_or(0)
    }

    /// `cur` の device の wire 上の住所 (`docs/plan_project_tabs.md` §1.2)。
    #[must_use]
    pub fn dev(&self, device_id: u64) -> common::protocol::DeviceAddr {
        common::protocol::DeviceAddr::new(self.cur.key, device_id)
    }

    /// `key` のタブを一時的に `cur` へ swap して `f` を回し、戻す
    /// (`docs/plan_project_tabs.md` §5.1 — 背景タブ宛の IPC event / autosave / 終了時の
    /// 保存確認など、「アクティブでないタブ」に既存 handler をそのまま効かせる唯一の口)。
    /// `key == cur.key` なら swap せずに回す。閉じたタブ (parked にも居ない) なら `None`。
    ///
    /// **描画中に呼ばない** — swap 中は `cur` が別タブなので、1 フレームだけ別のタブが見える。
    /// handler (`handle_event` の内側) と、frame 末に適用する Edit / sync だけが使う。
    pub fn with_project<R>(
        &mut self,
        key: common::protocol::ProjectKey,
        f: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        if key == self.cur.key {
            return Some(f(self));
        }
        let active = self.cur.key;
        if !self.tabs.swap_in(&mut self.cur, key) {
            return None;
        }
        let outer = self.tabs.visiting_from.replace(active);
        let outer_keep = std::mem::take(&mut self.tabs.keep_visited);
        let r = f(self);
        self.tabs.visiting_from = outer;
        // `f` の中でタブが切り替わっていなければ元 (active) を `cur` へ戻す。
        // 切り替わっていたら `cur` は既に新しいアクティブタブなので触らない。
        // `f` が訪問先をアクティブにした (`activate_visited_tab`) ときも戻さない。
        let keep = std::mem::replace(&mut self.tabs.keep_visited, outer_keep);
        if self.cur.key == key && !keep {
            let _ = self.tabs.swap_in(&mut self.cur, active);
        }
        Some(r)
    }

    /// **全タブ**に同じ処理を回す ([`Self::with_project`] を表示順に回すだけ)。
    ///
    /// 子プロセスが落ちた / アプリを終了する、のように **影響がアプリ全体に及ぶ**
    /// 後始末の唯一の口 (`docs/plan_project_tabs.md` §5.1)。呼ぶ側でループを書くと
    /// ネストが 2 段深くなり、「ここだけアクティブなタブしか畳んでいない」漏れも起きる。
    pub fn for_each_tab(&mut self, mut f: impl FnMut(&mut Self)) {
        for key in self.tabs.order.clone() {
            self.with_project(key, &mut f);
        }
    }

    /// [`Self::for_each_tab`] の「どれかが `true` を返したか」版。**短絡しない**
    /// (中止 / 後始末が目的なので、全タブで必ず回す)。
    pub fn any_tab_mut(&mut self, mut f: impl FnMut(&mut Self) -> bool) -> bool {
        let mut any = false;
        for key in self.tabs.order.clone() {
            any |= self.with_project(key, &mut f).unwrap_or(false);
        }
        any
    }

    /// `handle_event` の入口: event が **アクティブでないタブ** 宛 (`AppEvent::target_project`)
    /// なら、そのタブを `cur` へ swap して `handle_event` を回し `None` を返す (呼び出し側は
    /// 何もしない)。閉じたタブ宛 (遅延 event) は捨てる (人が選んだファイルだけは、
    /// 使わない理由を出すので `Some`)。アクティブなタブ宛 / デバイス全体の
    /// event は `Some(event)` でそのまま返す。
    pub(crate) fn deliver_to_target_tab(&mut self, event: crate::event::AppEvent) -> Option<crate::event::AppEvent> {
        let Some(key) = event.target_project() else {
            return Some(event);
        };
        if key == self.cur.key {
            return Some(event);
        }
        if self.tab(key).is_none() && matches!(event, crate::event::AppEvent::FileDialogResult { .. }) {
            return Some(event);
        }
        if self.with_project(key, move |app| app.handle_event(event)).is_none() {
            tracing::debug!(project = key.0, "event for a closed tab dropped");
        }
        None
    }

    /// Song 編集の標準口: 現在 dispatch 中 event の ambient scope で
    /// [`SongDoc::edit`] を呼ぶ。 1 event 内の複数呼び出しは 1 undo step に
    /// squash され、 Begin*/End* gesture 中は drag 全体が 1 step になる。
    /// export 中は `None` (編集拒否 + status message 予約)。
    /// id 構造が変わった編集の後は、消えた id を指す session 状態を掃除する (`reconcile_song_refs_after`)。
    pub fn edit_song<R>(&mut self, f: impl FnOnce(&mut common::model::Song) -> R) -> Option<R> {
        self.edit_song_rekeying(f, |_, _| {})
    }

    /// [`AppData::edit_song`] の、曲の中の id を張り替える編集用: `rekey` を編集の直後、消えた参照の掃除
    /// (`reconcile_song_refs_after`) の前に呼ぶ。掃除の後に写すと、移っただけの対象が消えた物として外される。
    pub(crate) fn edit_song_rekeying<R>(
        &mut self,
        f: impl FnOnce(&mut common::model::Song) -> R,
        rekey: impl FnOnce(&mut Self, &R),
    ) -> Option<R> {
        self.sync_export_lock();
        let scope = self.cur.song_doc.event_scope();
        let structure = self.cur.song_doc.structure_epoch();
        let r = self.cur.song_doc.edit(scope, f);
        if let Some(r) = &r {
            rekey(self, r);
        }
        self.reconcile_song_refs_after(structure);
        r
    }

    /// no-op 検出付き [`AppData::edit_song`] ([`SongDoc::edit_checked`] 参照)。
    /// 戻り値 = 「実際に編集が起きたか」 (export 中拒否は false)。
    pub fn edit_song_checked(
        &mut self,
        f: impl FnOnce(&mut common::model::Song) -> bool,
    ) -> bool {
        self.sync_export_lock();
        let scope = self.cur.song_doc.event_scope();
        let structure = self.cur.song_doc.structure_epoch();
        let changed = self.cur.song_doc.edit_checked(scope, f) == Some(true);
        self.reconcile_song_refs_after(structure);
        changed
    }

    /// ランチャーの再生状態だけを書く ([`SongDoc::edit_playback`] 参照): undo に積まず
    /// `*` も立てず、子プロセス sync だけ走る。戻り値 = 実際に書き換わったか。
    pub fn edit_playback(&mut self, f: impl FnOnce(&mut common::model::Song) -> bool) -> bool {
        self.sync_export_lock();
        self.cur.song_doc.edit_playback(f) == Some(true)
    }

    /// 時間を動かす Song 編集 (セクションの移動 / 複製 / 範囲削除、時間の挿入 / 削除 / 貼り付け) の
    /// 標準口。 closure が返した [`common::model::Ripple`] に、 **`Song` の外に住む
    /// 時間の範囲** — 再生ループ範囲 (session state、`common::model::LoopRegion`) と範囲選択 — も付いていかせる。
    /// 操作が新しい範囲を選ぶなら、この後で選び直す。
    ///
    /// 戻り値 = 起きた編集の時間の動き (何も起きなかった / export 中に拒否された = `None`)。
    pub fn edit_song_rippling(
        &mut self,
        f: impl FnOnce(&mut common::model::Song) -> Option<common::model::Ripple>,
    ) -> Option<common::model::Ripple> {
        let mut ripple = None;
        self.edit_song_checked(|song| {
            ripple = f(song);
            ripple.is_some()
        });
        let ripple = ripple?;
        let mut region = self.cur.transport.loop_region;
        region.apply_ripple(ripple);
        if region != self.cur.transport.loop_region {
            self.set_loop_region(region);
        }
        self.keep_camera_through(|app| app.ripple_time_selection(ripple));
        Some(ripple)
    }

    /// 派生データ正規化 / save 後 path 書換など undo 非対象の song 変更
    /// ([`SongDoc::normalize`]) の標準口。 `edit_song` と同じく **編集直前に
    /// export_lock を transport から同期する**。 これを経由せず
    /// `song_doc.normalize()` を直呼びすると export_lock が stale なままになり、
    /// export 中の口パク再生成適用等が render 中に LoadSong を送って書き出しを
    /// 壊す (song mutation の遮断は edit / normalize 双方でこの同期に依存する)。
    pub fn normalize_song<R>(&mut self, f: impl FnOnce(&mut common::model::Song) -> R) -> Option<R> {
        self.sync_export_lock();
        let structure = self.cur.song_doc.structure_epoch();
        let r = self.cur.song_doc.normalize(f);
        self.reconcile_song_refs_after(structure);
        r
    }

    /// 音源から決まる派生データ (r.md #157 のオーディオのコード検出) の書き込みの標準口
    /// ([`SongDoc::write_derived`])。`edit_song` / `normalize_song` と同じく **書く直前に export_lock を
    /// transport から同期する** (直呼びすると、走査の開始直後の書き込みが素通りして render 中に LoadSong を送る)。
    /// 戻り値 = `Some(changed)` (書き出し / 解析中の拒否は `None`)。
    pub fn write_derived_song(&mut self, f: impl FnMut(&mut common::model::Song) -> bool) -> Option<bool> {
        self.sync_export_lock();
        self.cur.song_doc.write_derived(f)
    }

    /// no-op 検出付き [`AppData::normalize_song`] ([`SongDoc::normalize_checked`]
    /// 参照)。 closure が `false` を返した (= 実際には song が変わらなかった)
    /// ときは epoch を bump しない = dirty 化 / 子プロセス再 sync を起こさない。
    /// `SlotPluginLoaded` backfill 等、 保存ファイルと同一な派生 re-write が
    /// 「開いただけで '*'」 を招くのを防ぐ (r.md #9)。 戻り値 = `Some(changed)`
    /// (export 中拒否は `None`)。
    pub fn normalize_song_checked(
        &mut self,
        f: impl FnOnce(&mut common::model::Song) -> bool,
    ) -> Option<bool> {
        self.sync_export_lock();
        let structure = self.cur.song_doc.structure_epoch();
        let changed = self.cur.song_doc.normalize_checked(f);
        self.reconcile_song_refs_after(structure);
        changed
    }

    /// song 凍結の単一保証点 (§7.5): export (audio freewheel / video render) 中は
    /// `SongDoc::edit` が編集を拒否する。 handle_event の gate を block-list へ反転
    /// した (song 遮断を event 単位の allow-list で担わない) 代わりに、 song
    /// mutation の遮断はこの 1 箇所 (edit_song / normalize_song チョークポイント) に
    /// 集約する。 export 状態は transport が SSoT なので、 編集直前に毎回同期する
    /// (別途 toggle する scatter を作らない = 「解除し忘れ」故障モードを消す)。
    /// `SongDoc` の編集ロックを現在のオフライン走査状況に合わせる。
    ///
    /// `edit_song` の入口だけでなく、**走査の開始 / 終了時にも呼ぶ**
    /// (`handler::loudness` / `handler::export`)。`edit_song` を経由せず
    /// `song_doc.edit` を直接呼ぶ経路 (BPM スクラブ等) があるので、入口同期だけだと
    /// 「走査が始まった直後の編集が素通りする」窓が残るため。
    pub(crate) fn sync_export_lock(&mut self) {
        self.cur.song_doc.set_export_lock(self.offline_render_busy());
    }

    /// **書き出し / 解析**が進行中か (WAV / video 書き出し・範囲ラウドネス解析)。
    ///
    /// [`Self::offline_render_busy`] との違いは clip bounce / Glue の焼き込みを
    /// 含まないこと。「走行中の plugin instance を再構成する round-trip を捨てる」
    /// 判断 (`app.rs` の block-list) はこちらを見る — bounce / 焼き込みは
    /// **自分の完了通知でその round-trip を行う**ので、広い述語で捨てると
    /// 自分の完了を握り潰して永久に終わらなくなる。
    #[must_use]
    pub fn export_or_analysis_busy(&self) -> bool {
        self.cur.export_or_analysis_busy()
    }

    /// engine の offline render (`export_running`) を占有する処理が進行中か。
    /// 書き出し / 解析に加えて **clip bounce と `J` (Glue) の焼き込み**を含む。
    ///
    /// engine は offline render を 1 本しか走らせられず、しかも bounce / 焼き込みは
    /// 「対象トラックだけを残した song」を `LoadSong` してから焼く。走行中に GUI が
    /// 編集すると frame flush が `LoadSong(full song)` を送って **render 中の song を
    /// 差し替える**ので、焼く対象が途中から変わる。よって「編集を止める / 再生を
    /// 止める / 別の走査を始めさせない」判断はこの 1 つの述語に集約する。
    #[must_use]
    pub fn offline_render_busy(&self) -> bool {
        self.cur.offline_render_busy()
    }
}
