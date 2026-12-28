//! S3b-1: AppData state group (RecordingState)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。

/// r.md #129 (§7.6): パラメーターのジェスチャーを**開いた面**。
///
/// 同じ `(track, target)` を 2 つの面が描く (Mixer 帯と Rack Par の同じつまみ / アレンジの
/// ヘッダ音量と Mixer フェーダー) とき、所有者に面が無いと、ドラッグしていない面が毎フレーム
/// End を出して undo が 2 フレームごとに 1 step 積まれ、録音も途切れる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamSurface {
    MixerStrip,
    Rack,
    /// 本体窓の中に浮かぶ、内蔵シンセの画面 (Rack の Par と同時に開ける)。
    DeviceWindow,
    MasterPanel,
    Transport,
    ArrangementHeader,
    PluginWindow,
    VideoPreview,
}

impl ParamSurface {
    /// 描画の存在で寿命を回収するか (`view::param_gesture::sweep_param_gestures`)。
    /// PluginWindow (IPC の End) と VideoPreview (preview 窓の drag end) は描画と無関係に閉じるので false。
    #[must_use]
    pub fn swept(self) -> bool {
        !matches!(self, Self::PluginWindow | Self::VideoPreview)
    }
}

/// 鳴らしている鍵盤プレビュー 1 音 (鍵盤レーン / ナッジ試聴)。r.md #130: **押している pitch と送った鍵盤を組で**
/// 持つ — 差分と「同じ音か」は書いた音の `pitch` で取り、消音は移調込みで送った `key` を止める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldPreview {
    pub track_id: u32,
    /// 押している (書いた音の) pitch。
    pub pitch: u8,
    /// 実際に送った鍵盤 (`AppData::send_preview_on`)。`None` = 移調で範囲外になり送っていない。
    pub key: Option<u8>,
}

/// ピアノロールで掴んで動かしているノート (試聴用、`AppEvent::NoteDragAudition`)。
#[derive(Debug, Clone, PartialEq)]
pub struct NoteDragAudition {
    /// `(ノート, content-local の開始拍, pitch)`。拍と pitch は離したときに確定する値。先頭が掴んだノート。
    pub notes: Vec<(crate::note_ops::NoteKey, f64, u8)>,
    pub commit: DragCommit,
}

/// ノートのドラッグをいま離すと何が起きるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragCommit {
    /// 何も動かない (click)。
    InPlace,
    /// 移動 (Snap on Draw が掛かる)。
    Move,
    /// 複製 (Ctrl)。元のノートは残り、Snap on Draw は掛からない。
    Copy,
}

/// [`NoteDragAudition`] と、それで鳴らしている音。
#[derive(Debug, Clone, PartialEq)]
pub struct DragAuditionState {
    pub notes: NoteDragAudition,
    pub held: Vec<HeldPreview>,
}

pub struct RecordingState {
    /// Phase 4 (`docs/plan_automation.md` §6): automation recording mode。
    /// transport bar の 4 way toggle (Read / Touch / Latch / Write) で切替。
    /// session-only / Undo 対象外 (= 起動時 `Read`、 project 保存対象外)。
    /// 起動時の値は Bitwig / Ableton Live / Reaper と同じく `Read`。
    /// Phase 4 Step C+ で audio thread もこの値を読んで recording lane の
    /// curve eval をバイパスし、 GUI からの knob 値を `playhead_beat`
    /// 起点に point として書き込む。
    pub recording_mode: common::model::RecordingMode,
    /// r.md #51: ユーザーが録音したいと言っているか (= Rec ボタンの点灯状態)。
    /// **daw_gui が持つ唯一の録音状態**で、これが意思、[`Self::live`] が事実。
    /// `start_recording` で true、パンチアウト / 停止 / 書き出し / 子プロセス
    /// crash で false。 session-only / Undo 対象外。
    pub requested: bool,
    /// r.md #51: 今この瞬間ノートを記録してよいか (audio engine の
    /// `AudioBridge::recording_live` の観測ミラー、writer は `on_tick` 1 箇所)。
    ///
    /// `録音要求あり && 再生中 && count-in 完了` を engine が判定して publish する。
    /// GUI 側で導出しないのは、次の 2 つを構造的に防ぐため:
    ///
    /// - 停止 / 一時停止中に書くと凍ったプレイヘッドへノートが積み上がる。
    /// - count-in の残量 `0` は「まだ始まっていない」と「終わった」の両方を
    ///   意味するので、要求直後の stale な Tick で count-in を飛ばす。
    pub live: bool,
    /// Phase 7 B4 Step C (2026-05-13): count-in bars (0 / 1 / 2)。 transport
    /// bar の dropdown で設定、 default 0。 session-only state。
    pub count_in_bars: u8,
    /// Phase 7 B4 Step D (2026-05-13): 押している最中の録音ノート。
    /// `(track_id, key) → (start_beat, note_id)`。
    ///
    /// note_off で `start_beat` を取り出して `length_beats = playhead - start` を
    /// 確定する。 **どのノートかは `note_id` で確定する** (r.md #51、不変条件 1):
    /// 旧実装は `start_beat` と pitch の値照合で探し直していたので、同じ位置に
    /// 同じ高さのノートが 2 本あると常に 1 本目に当たり、2 本目以降が仮の長さ
    /// (0.05 拍) のまま残った。 録音セッションのクローズで、押しっぱなしのぶんも
    /// ここを見て長さを確定する。
    pub midi_recording_active_notes:
        std::collections::HashMap<(u32, u8), (f64, u32)>,
    /// r.md #51: モニターで鳴らしている `(track_id, 弾いた pitch) → 送った鍵盤`。
    ///
    /// 録音待機トラックは transport 状態に関わらず入力を発音する
    /// (一般的なインプットモニター) ので、note-off を取りこぼすと音が鳴り
    /// 続ける。 arm 解除 / パニック / 停止で確実に消音するための held-value。
    /// r.md #130: 値は移調込みで **送った鍵盤**。消音はこれを止める (弾いた pitch から移調し直すと、
    /// 押している間に移調が変わったとき別の鍵盤を止めにいく)。範囲外で送らなかった音は載せない。
    pub monitor_notes: std::collections::HashMap<(u32, u8), u8>,
    /// Phase 7 B4 Step C (2026-05-13): count-in 開始前の metronome_enabled
    /// 状態 snapshot。 count-in 中だけ強制 ON にし、録音セッションのクローズで
    /// 元の値へ戻す (= user の「click off」 設定を尊重しつつ count-in 中は
    /// guide が聞こえる)。 `None` = 強制 ON していない (count-in 無しの録音を
    /// 含む) ので復元不要。 r.md #51: 旧実装は count-in の有無に関わらず
    /// snapshot していたため、count-in Off の録音中にユーザーがメトロノームを
    /// 切り替えると録音終了時に巻き戻されていた。
    pub metronome_enabled_pre_recording: Option<bool>,
    /// Phase 7 B1-M Step 2 (2026-05-13): MIDI Learn の bind 待ち target。
    /// `Some` なら次に来る MIDI CC をこの target に bind (= `Song.midi_bindings`
    /// に追加 + None に戻す)。 `None` (default) なら CC は既存 binding lookup
    /// で target に値を流す (= 通常モード)。 transport bar の「MIDI Learn」
    /// button で `StartMidiLearn(target)` 経由で Some 化、 `CancelMidiLearn`
    /// or 1 度の CC 受信 (= bind 確定) で None に戻る。
    pub midi_learn_target: Option<common::model::BindingTarget>,
    /// Phase 4 Step B (`docs/plan_automation.md` §6): 現在 user が触っている
    /// (= dragging) parameter の集合。 mixer / inspector / lane default knob
    /// の press で insert、 release で remove。 plugin GUI 経由の gesture も
    /// CLAP `CLAP_EVENT_PARAM_GESTURE_BEGIN/END` IPC からここに反映する
    /// (Phase 2c の `PluginParamTouchedFromChild` は begin のみ送るので
    /// end の IPC 追加は Step B follow-up)。 session-only / Undo 対象外。
    /// Step C で audio thread はこの set を読んで該当 lane の curve eval
    /// を bypass する。 `latched_param_gestures` (= Latch mode 用に保持する
    /// "1 度触れた parameter") と組み合わせて、 Read/Touch/Latch/Write の
    /// 4 mode の挙動差を audio thread 側で実現する。
    ///
    /// r.md #129 (§7.6): 値は **その gesture を開いた面**。閉じられるのは同じ面だけで、
    /// 別の面の「非ドラッグ」は所有者を奪わない。
    pub active_param_gestures:
        std::collections::HashMap<(u32, common::model::AutomationTarget), ParamSurface>,
    /// Phase 4 Step C (`docs/plan_automation.md` §6): `Latch` / `Write` mode
    /// で「再生中に 1 度でも触れた parameter」 を transport stop まで保持する
    /// set。 `ParamGestureBegin` が `is_playing == true` 中に発火すると
    /// 即時 insert され、 `stop()` で clear される。 `Touch` mode では使われ
    /// ない (= active_param_gestures だけが「現在 recording 中」 を意味する)。
    /// audio thread への通知は active ∪ latched の和集合を毎 tick 送る (Step
    /// C-2 で IPC `SetRecordingLanes` が landing したら lock-free 化、 当面
    /// は per-tick LoadSong で済ます)。 session-only / Undo 対象外。
    pub latched_param_gestures:
        std::collections::HashSet<(u32, common::model::AutomationTarget)>,
    /// Phase 4 Step C: parameter ごとの「直近 record した beat」 を保持する
    /// throttle 用 map。 audio bridge tick は ~60Hz、 BPM=120 で 1/64 beat
    /// は ~31ms。 同 tick 内で同じ playhead に何度も point insert しない
    /// よう、 `playhead - last_beat >= 1/64` のときだけ insert する。
    /// `stop()` で clear。 session-only / Undo 対象外。
    pub recording_last_beat:
        std::collections::HashMap<(u32, common::model::AutomationTarget), f64>,
    /// Phase 4 Step C-2: 直近 `AudioCommand::SetRecordingLanes` で audio thread
    /// に送った recording lane set のスナップショット。 GUI の currently
    /// recording set (= active ∪ latched, mode 依存) と diff を取って、 変化
    /// したときだけ IPC を送信する。 LoadSong は set が「縮んだ」 (= 1 度
    /// recording 終了した lane が出た) ときに送る (= audio thread が curve
    /// eval に戻るときに最新 points を読ませる)。 session-only / Undo 対象外。
    pub last_sent_recording_lanes:
        std::collections::HashSet<(u32, common::model::AutomationTarget)>,
    /// 鍵盤レーン click のプレビュー発音中の音 (gui_01 #055,
    /// `docs/plan_pianoroll_keyboard_preview.md`)。 widget の
    /// `PianoRollResponse::keyboard_active_pitch` を前フレーム値と差分して
    /// note-on/off を導出するための held-value。 押下開始した track id を pitch
    /// と一緒に持つことで、 note-off を必ず note-on と同じ track へ送る
    /// (glissando / release で stuck note を防ぐ)。 `None` で発音なし。
    /// session-only (project save には含めない)。
    pub preview_note: Option<HeldPreview>,
    /// r.md #67: カーソルキー (↑/↓) で音程を変えたときに短く鳴らす試聴音
    /// `(鳴らしている音, 消音予定時刻)`。
    ///
    /// 鍵盤レーンの [`Self::preview_note`] とは **別枠**。 あちらは「押している間ずっと
    /// 鳴らす」 held-value で、 widget が毎フレーム差分して note-off を送るため、
    /// キー操作由来の発音を載せると 1 フレームで消えてしまう。 こちらは時間で自動消音する
    /// one-shot (`AppData::expire_nudge_audition` が `on_tick` から回収)。
    /// session-only / Undo 対象外。
    pub nudge_audition: Option<(Vec<HeldPreview>, std::time::Instant)>,
    /// ピアノロールで掴んでいるノートの発音 (`handler::note_audition`)。session-only / Undo 対象外。
    pub drag_audition: Option<DragAuditionState>,

    pub step_cursor_beat: f64,
    pub step_size_beats: f64,
    /// Phase 7 B5 (`docs/plan_scale.html` §5.2): Snap Live Input toggle。 ON
    /// のとき MIDI 録音中の note_on pitch を `Song.scale_at(playhead).snap(pitch)`
    /// で in-scale に寄せる。 transport bar の toggle で切替、 dirty は立てないが
    /// `ViewState` で保存する。 step input (recording 停止中の MIDI input) には適用しない
    /// (= pitch を「聞いて」 決める用途、 Cubase / Bitwig も同方針)。
    pub snap_live_input: bool,
    /// r.md #156: engine に頼んで結果 (`AudioEvent::AudioTakesFinished`) を待っているオーディオ入力の録音
    /// (`handler::audio_rec`)。パンチアウトの直後にパンチインすると 2 つ並ぶ。session-only。
    pub audio_takes: Vec<crate::handler::audio_rec::PendingAudioTake>,
    /// r.md #156: 次の録音の `take_id` (このタブの中で一意)。
    pub next_audio_take_id: u64,
    /// r.md #156: いま録っているオーディオ入力の録音の、レーンに伸びていく帯 (`handler::audio_rec`)。
    /// `None` = 録っていない。session-only。
    pub audio_rec_region: Option<crate::handler::audio_rec::LiveTakeRegion>,
    /// r.md #156: 書き出し / 焼き込みの間 (曲を編集できない) に届いた録音の結果。終わったらクリップにする
    /// (`AppData::audio_rec_tick`)。録音中に書き出しを始めると録音が閉じ、その結果が書き出しの最中に届く。
    pub deferred_audio_takes: Vec<common::audio_take::AudioTakesFinished>,
}
