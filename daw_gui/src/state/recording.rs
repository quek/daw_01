//! S3b-1: AppData state group (RecordingState)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。
use std::sync::Arc;

use common::model::{ClipKey, NoteLanding};

use crate::handler::automation_record::RecordingKey;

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
    /// 歌うトラックで歌わせる声 (`None` = トラックで選んでいるクリップの声)。
    pub singer: Option<u32>,
}

/// ピアノロールで掴んで動かしているノート (試聴用、`AppEvent::NoteDragAudition`)。どちらも先頭が掴んだノート。
#[derive(Debug, Clone)]
pub enum NoteDragAudition {
    /// いま離しても何も動かない (click)。
    InPlace(Vec<crate::note_ops::NoteKey>),
    /// いま離すとこう置く。
    Placed(Arc<NoteLanding>),
}

impl PartialEq for NoteDragAudition {
    /// 計画は、作り直したときだけ別の `Arc` になる (`widgets::piano_roll::held_plan`)。
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::InPlace(a), Self::InPlace(b)) => a == b,
            (Self::Placed(a), Self::Placed(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// [`NoteDragAudition`] と、それで鳴らしている音。
#[derive(Debug, Clone, PartialEq)]
pub struct DragAuditionState {
    pub notes: NoteDragAudition,
    pub held: Vec<HeldPreview>,
}

/// アレンジへ録っているトラック 1 本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedRow {
    pub track: u32,
    /// オーディオ入力から録っている。書き先は録音の始まりに決まるので、待機を外しても録り続ける。
    pub audio: bool,
    /// 録音が始まったら、`Song` の行をアレンジへ返す (engine には頼んである)。
    pub returning: bool,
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
    /// `(track_id, key) → (弾いた曲の拍, 書いたノートの住所)`。
    ///
    /// note_off で `start_beat` を取り出して `length_beats = playhead - start` を
    /// 確定する。 **どのノートかはクリップとノートの id で確定する** (r.md #51、不変条件 1。拍からクリップを
    /// 引き直すと、押している間にクリップが動いたとき別のクリップに当たる):
    /// 旧実装は `start_beat` と pitch の値照合で探し直していたので、同じ位置に
    /// 同じ高さのノートが 2 本あると常に 1 本目に当たり、2 本目以降が仮の長さ
    /// (0.05 拍) のまま残った。 録音セッションのクローズで、押しっぱなしのぶんも
    /// ここを見て長さを確定する。
    pub midi_recording_active_notes:
        std::collections::HashMap<(u32, u8), (f64, crate::note_ops::NoteKey)>,
    /// 歌詞の本文のあるクリップへ録っている間、歌の合成と口パクの作り直しを録り終えるまで待たせる。1 音入るとその先の字が全部
    /// ずれるので、弾くたびに合成すると、鳴っている歌の残り全部がそのつど作り直しになる。曲のかなは待たずに変わる。
    pub holds_singing: bool,
    /// オフライン描画を始めるので録音を終えた (`handler::ended_recording`)。弾き続けた音をステップ入力に回さない (自分で録音を
    /// 止めたのではないので、選んでいるクリップの頭へ書かれると困る)。その録音の再生が止まるか、
    /// もう一度録り始めるまで。
    pub ended_by_render: bool,
    /// r.md #51: モニターで鳴らしている `(track_id, 弾いた pitch) → 送った鍵盤`。
    ///
    /// 録音待機トラックは transport 状態に関わらず入力を発音する
    /// (一般的なインプットモニター) ので、note-off を取りこぼすと音が鳴り
    /// 続ける。 arm 解除 / パニック / 停止で確実に消音するための held-value。
    /// r.md #130: 値は移調込みで **送った鍵盤**。消音はこれを止める (弾いた pitch から移調し直すと、
    /// 押している間に移調が変わったとき別の鍵盤を止めにいく)。範囲外で送らなかった音は載せない。
    pub monitor_notes: std::collections::HashMap<(u32, u8), u8>,
    /// いまの録音でアレンジへ録るトラック (`AppData::sync_recorded_rows`)。session-only。
    pub recorded_rows: Vec<RecordedRow>,
    /// 読み込み待ちで録音の始まりを預かっている間に、手でセルを撃ったトラック (録音が始まっても、アレンジへ返さない)。
    pub fired_before_recording: Vec<u32>,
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
    /// いま握っている (ドラッグ中の) パラメータと、それを**握った面**。つまみ / プラグインの窓 / プレビューの枠が同じ表に
    /// 入る。書き換えるのは `handler/param_gesture.rs` の `hold_params` / `release_params`。session-only / Undo 対象外。
    ///
    /// r.md #129 (§7.6): 離せるのは握った面だけで、別の面の「非ドラッグ」は所有者を奪わない。
    pub active_param_gestures: std::collections::HashMap<RecordingKey, ParamSurface>,
    /// オートメーションを録っている (動き出すのを待っている) パラメータ ([`crate::handler::automation_record`])。
    /// session-only / Undo 対象外。
    pub param_recordings:
        std::collections::HashMap<RecordingKey, crate::handler::automation_record::ParamRecording>,
    /// オートメーションの録音の編集を入れる undo step: 最後にパラメータを掴んだ操作の step。session-only。
    pub automation_step: Option<crate::state::EditScope>,
    /// 頭出しした先の拍と時刻。engine がそこへ着くまでに届く刻みは、オートメーションの録音に使わない。session-only。
    pub automation_seek: Option<(f64, std::time::Instant)>,
    /// Phase 4 Step C-2: 直近 `AudioCommand::SetRecordingLanes` で audio thread
    /// に送った recording lane set のスナップショット。いま書いている集合 (`currently_recording_lanes`) と違うときだけ送る。
    /// session-only / Undo 対象外。
    pub last_sent_recording_lanes: std::collections::HashSet<RecordingKey>,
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

    /// ステップ入力のスイッチ (ピアノロールの上の Step Input)。入っていて、止まっている間だけ書く (`AppData::step_input_cursor`)。曲にも
    /// 設定にも残さず、いつも切から始める: 入れたままにして、後から弾いた音で知らないうちに曲が変わらないように。
    pub step_input: bool,
    /// ステップ入力で続けて書いているもの。`None` や別のクリップなら、窓の頭から (`AppData::step_input_cursor`)。
    pub step_run: Option<StepRun>,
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
    /// クリップになったが、控えにも保存にもまだ書けていないかもしれない録音。session-only。
    pub unwritten_takes: Vec<UnwrittenTake>,
    /// セルへの録音の台帳。session-only。
    pub cell_takes: crate::state::cell_take::CellTakes,
}

/// クリップになった録音の、録っていたときの名前 (`common::audio_take::UNFINISHED_TAKE_SUFFIX`)。中身は普通の名前と同じ。
/// クリップの載った控えか保存を書けるまで残し、その前に落ちても掃除に消されないようにする。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwrittenTake {
    pub source: common::model::AudioSourceId,
    pub file: std::path::PathBuf,
}

impl RecordingState {
    /// 録音中か、閉じる前に待つべき録音の結果があるか。
    #[must_use]
    pub fn is_unsettled(&self) -> bool {
        let now = std::time::Instant::now();
        let waits = |until: Option<std::time::Instant>| until.is_none_or(|until| now < until);
        self.requested || self.audio_takes.iter().any(|t| waits(t.wait_until)) || self.cell_takes.iter().any(|t| waits(t.wait_until))
    }

    /// `song` を書けたら消してよい、[`UnwrittenTake`] のファイル。`song` の参照は `project_dir` で解決し、そこに実体が無ければ
    /// 消さない (保存先へ運べなかった)。もう消えたものは忘れる (消すのは書き手のスレッド)。
    pub fn takes_written_with(
        &mut self,
        song: &common::model::Song,
        project_dir: Option<&std::path::Path>,
    ) -> Vec<std::path::PathBuf> {
        self.unwritten_takes.retain(|t| t.file.exists());
        let readable = |id| {
            let source = song.media.audio_sources.get(id);
            source.and_then(|s| s.path.resolve(project_dir)).is_some_and(|path| path.is_file())
        };
        self.unwritten_takes.iter().filter(|t| readable(&t.source)).map(|t| t.file.clone()).collect()
    }

    /// 曲を捨てる (閉じる / 終了 / 置き換え): クリップの無い録音として残さない。
    pub fn retire_unwritten_takes(&mut self) {
        let files: Vec<_> = std::mem::take(&mut self.unwritten_takes).into_iter().map(|t| t.file).collect();
        crate::unsaved_place::remove_files(&files, "take name of a retired document");
    }

    /// 結果を待っている録音のファイル。
    pub fn take_files(&self) -> impl Iterator<Item = &std::path::PathBuf> {
        let cells = self.cell_takes.iter().filter_map(|t| t.audio.as_ref()).map(|a| &a.file);
        self.audio_takes.iter().flat_map(|t| &t.tracks).map(|p| &p.file).chain(cells)
    }

    /// 録音のファイルのうち、どの曲にもまだ書けていないもの: 結果を待っているものと、控えに載るまで残しているもの。
    pub fn held_files(&self) -> impl Iterator<Item = &std::path::PathBuf> {
        self.take_files().chain(self.unwritten_takes.iter().map(|t| &t.file).filter(|f| f.exists()))
    }
}

/// ステップ入力で、1 つのクリップに続けて書いたノート。次に書く所は、いま曲に在る最後のノートの後ろ: 取り消せば戻り、やり直せば
/// 進む。終わりは、書いたときといまの遅い方 (伸ばしたり結合したりすればその後ろから、割ったり前へ動かしたりしても、打ち終えた
/// 所より前へは戻らない)。
#[derive(Debug, Clone, PartialEq)]
pub struct StepRun {
    pub clip: ClipKey,
    /// 書き始めた所 (中身の拍)。
    start: f64,
    /// 書いたノートの id と、書いたときの終わり。
    written: Vec<(u32, f64)>,
}

impl StepRun {
    pub fn starting_at(clip: ClipKey, start: f64) -> Self {
        Self { clip, start, written: Vec::new() }
    }

    /// 次に書く所。`notes` = クリップのいまのノート。
    pub fn next(&self, notes: &[common::model::Note]) -> f64 {
        let now = |id: u32| notes.iter().find(|n| n.id == id).map(|n| n.start_beat + n.duration_beats);
        self.written.iter().rev().find_map(|&(id, end)| Some(now(id)?.max(end))).unwrap_or(self.start)
    }

    /// `end` で終わるノート `id` を書いた。
    pub fn wrote(&mut self, id: u32, end: f64) {
        self.written.push((id, end));
    }
}
