//! S3b-1: AppData state group (TransportState)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。

use super::live_readouts::LiveReadouts;
use crate::app::{ExportStage, PendingExport};

/// 再生をどこから・どう始めるか ([`crate::app::AppData::start_transport`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayFrom {
    /// ホーム ([`TransportState::home_beat`]) へ頭出しして `Play`。 Space / Rec。
    /// 停止中にセルを撃ったときもこれ (セルの周回の原点を小節線に乗せる)。
    Home,
    /// いま見えているプレイヘッド ([`TransportState::playhead_beat`]) から `PlayContinue`
    /// (= 鳴っていたセルも頭出しせず続き)。 Shift+Space (r.md #118)。
    Continue,
}

/// 再生の始め方 ([`crate::app::AppData::start_transport`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayRequest {
    pub from: PlayFrom,
    /// アレンジへの録音として走り出す。
    pub record: bool,
    /// 曲に入る前に数える長さ (samples、`0` = 数えない)。
    pub count_in: u64,
    /// セルに置いたホーム ([`TransportState::cell_home`]) があれば、そのセルもそこから一緒に鳴らす。どこからかは走り出すときに
    /// 読む (読み込みを待つ間に置き直しても効く)。
    pub cell_home: bool,
}

impl PlayRequest {
    #[must_use]
    pub fn plain(from: PlayFrom) -> Self {
        Self { from, record: false, count_in: 0, cell_home: false }
    }
}

/// plugin の読み込み (と plugin state の往復) が確定するのを待ってから始めるオフライン描画
/// ([`TransportState::pending_render`]、門は `AppData::offline_render_must_wait`)。
///
/// 再生の A7 ([`TransportState::pending_play`]) と同じ規則: 読み込み中の plugin は engine で鳴らない (トラックごと
/// グラフから外れるか素通し、r.md #131) ので、そのまま焼くとその plugin の音が入らない。要求は **入口の引数** として持ち、読み込みが
/// 確定したら同じ入口から始め直す (対象が消えていないか / 音声エンジンがあるか、の入口の検査も通り直す)。動画は口パクの
/// 作り直しも待つ (`AppData::lipsync_pending`)。
#[derive(Debug, Clone)]
pub enum PendingRender {
    /// Export WAV の保存先を選んだ後 ([`crate::app::AppData::export_wav_to`])。
    Wav { path: std::path::PathBuf, range: Option<(f64, f64)> },
    /// Export Video の保存先を選んだ後 ([`crate::app::AppData::action_begin_export_mp4`])。
    Video { output_path: std::path::PathBuf, range_beats: Option<(f64, f64)>, opts: VideoExportOpts },
    /// 範囲ラウドネス解析 ([`crate::app::AppData::begin_loudness_analysis`])。
    Loudness { range: Option<(f64, f64)> },
    /// Bounce In Place / with FX ([`crate::app::AppData::request_bounce`])。どう焼くかは `BounceBatch` が持つ。
    Bounce { target: common::model::ClipKey },
    /// `J` の audio 焼き込み ([`crate::app::AppData::glue_selection`])。`sel` = `J` を押した時点の範囲。
    Glue { sel: common::model::TimeSelection, label: &'static str },
}

impl PendingRender {
    /// 利用者に見せる操作名。
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Wav { .. } => crate::app::ExportRangeKind::Wav.name(),
            Self::Video { .. } => crate::app::ExportRangeKind::Mp4.name(),
            Self::Loudness { .. } => crate::app::ExportRangeKind::Loudness.name(),
            Self::Bounce { .. } => "Bounce",
            Self::Glue { .. } => "Glue",
        }
    }

    /// 書き出し (進捗オーバーレイが出す) か。
    #[must_use]
    pub fn is_export(&self) -> bool {
        matches!(self, Self::Wav { .. } | Self::Video { .. })
    }

    /// 待っている間も、走っている間と同じく画面を塞いで再生を止めるか (書き出し / 解析)。Bounce / Glue は走っている
    /// 間も画面を塞がないので、待っている間も編集と再生を続けられる (歌唱の合成待ちと同じ)。
    #[must_use]
    pub fn blocks_screen(&self) -> bool {
        matches!(self, Self::Wav { .. } | Self::Video { .. } | Self::Loudness { .. })
    }
}

/// export ダイアログで選んだ映像の書き出し設定 (per-export。Song / preview には永続しない)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoExportOpts {
    /// 出力解像度 `(w, h)`。
    pub resolution: (u32, u32),
    pub framerate: f32,
    /// DAW の画面ごと書き出す (`docs/plan_daw_screen_mv.md` P3)。`false` = 映像トラックだけ。
    pub screen: bool,
}

/// DAW の画面ごとの書き出し (`docs/plan_daw_screen_mv.md` P3) の要求。音声の前段が終わったら
/// [`crate::app::AppData::begin_screen_export`] が置き、runner (`view::runner::screen_export`) が拾って回す
/// (UI を描くのは窓の renderer なので、AppData の handler からは始められない)。
#[derive(Debug)]
pub struct ScreenExportRequest {
    pub project: common::protocol::ProjectKey,
    pub path: std::path::PathBuf,
    /// 前段が書いた音声 (隣に sidecar)。
    pub audio_wav: std::path::PathBuf,
    pub range_beats: Option<(f64, f64)>,
    pub opts: VideoExportOpts,
    /// 映るプラグインエディタの絵。
    pub reel: Option<crate::editor_reel::EditorReel>,
}

/// 1 ステップ video export の後段 ([`TransportState::pending_video_export`])。音声 render と
/// 同時に立ち、`ExportWavComplete` でまとめて取り出す。
#[derive(Debug)]
pub struct PendingVideoExport {
    /// mp4 の出力先。
    pub path: std::path::PathBuf,
    /// **拍** レンジ `(start_beat, end_beat)`。`RenderConfig::with_range_beats` へ渡す (音声 temp WAV も
    /// 同じ窓に trim 済みなので A/V が揃う)。 `None` = 全曲。
    pub range_beats: Option<(f64, f64)>,
    pub opts: VideoExportOpts,
    /// いま走っているのは範囲の**直前**の書き出し (可視化に渡す音を録るためだけ)。終わったら範囲の本番へ進む。
    pub rendering_lead: bool,
    /// 画面に映るエディタの絵を撮っている間。
    pub capture: Option<crate::editor_reel::EditorCapture>,
}

pub struct TransportState {
    /// Phase 7 B3 (2026-05-13): メトロノーム on/off。 transport bar の
    /// toggle button で切り替え、 `AppEvent::SetMetronomeEnabled(bool)` で
    /// 更新 → `AudioCommand::SetMetronomeEnabled { project: self.pk(), enabled: bool }` を audio に送信。
    /// audio thread は内蔵 click 音 (sine + linear envelope decay、 accent:
    /// downbeat 880Hz / 他 440Hz) を master mix に重ねる。 起動時 default
    /// false。 session-only (project save には含めない)。
    pub metronome_enabled: bool,

    // -------- Playback / metering --------
    /// r.md #51: audio engine が今 transport を回しているか
    /// (`AudioBridge::playing` の観測ミラー)。
    ///
    /// **writer は `on_tick` ただ 1 箇所**。GUI 側で「Play を送ったから再生中の
    /// はず」という記憶を持つと、engine が自分で止まったとき (曲末 auto-stop /
    /// 書き出し / crash) や、GUI 以外の経路で走り出したときに食い違う。実際、
    /// 旧実装は Rec 単独録音でこれが食い違い、プレイヘッド凍結・オートメーション
    /// 未記録・曲末で止まらない、が一度に起きていた。
    ///
    /// 観測なので Play を押してから true になるまで最大 1 tick (33ms) 遅れる。
    /// プレイヘッド自身が同じ面から来るので、表示上の齟齬は生じない。
    pub is_playing: bool,
    /// r.md #51: count-in の残り samples (`AudioBridge::preroll_remaining_samples`
    /// の観測ミラー)。0 = count-in 中でない。**これ単体で「count-in が終わったか」を
    /// 判定しない** — 0 は「まだ始まっていない」も意味する。録音実体の開始は
    /// `recording.live` を見る。
    pub preroll_remaining: u64,
    /// 再生ループ (ON/OFF + 範囲) の live SSoT。 ループは「作った中身」 ではなく
    /// 「聴き方の都合」 なので `Song` には置かず、 ズーム / スクロールと同じく
    /// ここ (session state) が持ち `ViewState` で永続化する = **変えても dirty
    /// (`*`) にならないが保存される**。 更新は必ず [`AppData::set_loop_region`]
    /// 経由 (state と audio engine への `SetLoop` を 1 か所で揃える)。
    pub loop_region: common::model::LoopRegion,
    /// いま見えているプレイヘッド。 再生中は engine の観測値 (`on_tick`)、 停止中は
    /// **止まった位置** (r.md #121: 停止でホームへ巻き戻さない。 アレンジもピアノロールも
    /// 同じ値を描くので食い違わない) か、 明示 seek で置いた位置。
    pub playhead_beat: Option<f64>,
    /// ホーム = Space (と Rec) が再生を始める位置 (Live の insert marker、 r.md #121)。
    /// 決まるのは **明示 seek** (ruler click / `f` / Home / End) と、 まだ無いときの最初の
    /// 再生開始だけ。 停止では動かない (停止位置は `playhead_beat` に残る)。 `None` = この曲で
    /// まだ一度も置いていない。 アレンジ / ピアノロールのルーラーに ▽ で描く
    /// (`draw_home_marker`)。 Shift+Space ([`crate::app::AppData::play_continue`]) はホームを
    /// 使わず `playhead_beat` から続ける。
    pub home_beat: Option<f64>,
    /// ランチャーのセルに置いたホーム: 次の Space が、そのセルをこの拍 (中身の拍) から鳴らす。曲の残りは
    /// `home_beat` から。最後に置いた方が効くので、曲のホームを置くか、その行を別のもの (停止・アレンジ・別のセル) に
    /// 替えると消える。読むのは [`crate::app::AppData::cell_home_phase`] 経由。
    pub cell_home: Option<(crate::event_launcher::LauncherCellKey, f64)>,
    /// パニックボタンが立てる「遅延 reinit」 の起点時刻。 `Some` の間、
    /// `on_tick` が [`PANIC_REINIT_DELAY`] 経過で `ReinitAllPlugins` を plugin host
    /// に送って `None` に戻す。 master の declick フェードアウト完了後に plugin の
    /// detach を起こすための遅延（段差クリック回避、 [`Self::panic`] 参照）。
    pub panic_reinit_due: Option<std::time::Instant>,
    /// パニックの declick が「ミュート解除待ち」 か。 `panic` で `true`、
    /// `ReinitAllPlugins` の完了通知 `PluginsReinitDone` を受けた時に engine へ
    /// `PanicRelease` を送って `false` に戻す。 ミュート解除を reinit 完了に結び
    /// つけるためのフラグ（[`Self::panic`] 参照）。
    pub panic_release_pending: bool,
    /// 音を測った表示値 (メーター / 変調 / ボイス)。
    pub live: LiveReadouts,
    /// `start_transport` が読み込み待ち (`pending_plugin_loads` / asset decode) で queue した
    /// 再生要求 (録音として・count-in 付き、まで含む)。 `Some` の間は、読み込みと decode が揃った event の終わりに
    /// `resume_after_plugin_loads` が再発火する。
    pub pending_play: Option<PlayRequest>,
    /// plugin の読み込みが確定するのを待っているオフライン描画 ([`PendingRender`])。同時に 1 つ (engine の offline
    /// render は 1 本なので、待っている間はほかの描画を始めない)。読み込みが全部確定した event の終わりに
    /// `resume_after_plugin_loads` が入口から始め直す。
    pub pending_render: Option<PendingRender>,
    /// 進行中 export の現在フェーズ + 進捗 ([`ExportStage`])。音声 freewheel
    /// (標準 WAV export / video 前段) は daw_audio の `ExportWavProgress`、映像
    /// render (video 後段) は daw_gui の `ExportProgress` で更新。`None` = export
    /// 非実行。進捗オーバーレイ表示・入力 gate・再生抑止の単一真実源。
    pub export_stage: Option<ExportStage>,
    /// 音声 freewheel フェーズ (`AudioRender`) の最後に進捗が動いた時刻。export
    /// 開始時と各 `ExportWavProgress` で更新する。`on_tick` の watchdog が、
    /// daw_audio が（crash でなく）hang して完了通知も進捗も来ない状態を検出して
    /// overlay を強制解除するために使う（永久ロック防止）。`None` = 音声 render 非実行。
    pub export_progress_at: Option<std::time::Instant>,
    /// 実行中 export のキャンセルフラグ。UI の Cancel ボタンで `true` にすると
    /// render loop が次フレームで中断し出力を破棄する。`None` = export 非実行。
    pub export_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// 動画のファイルを閉じるまでを受け持つスレッド。`None` = まだ起こしていない (画面ごとの書き出しは、コマを
    /// 描き終えてから起こす)。終了の処理がこの終わりを待つ ([`Self::is_writing_video`])。
    pub export_worker: Option<std::thread::JoinHandle<()>>,
    /// 1 ステップ video export 中、 音声レンダリング完了待ちの後段。
    /// export ダイアログで mp4 を選ぶ → 音声を temp WAV へ自動レンダリング →
    /// `ExportWavComplete` でこの設定の video export（+ WAV mux）を開始する。
    /// `None` = 音声レンダリング待ちでない。
    pub pending_video_export: Option<PendingVideoExport>,
    /// 画面ごとの書き出しの要求 (runner が拾うまで)。
    pub screen_export_request: Option<ScreenExportRequest>,
    /// 画面の書き出しに映すエディタ。撮り終えた後も、書き出しが終わるまで閉じない。
    pub export_editors: std::collections::BTreeSet<u64>,
    /// 書き出しの完了の知らせに足す文。
    pub export_note: Option<String>,
    /// 自動レンダリングした音声 temp WAV。video export 完了後に削除する。
    pub export_temp_wav: Option<std::path::PathBuf>,
    /// a WAV export request held while the plugin host reinitialises
    /// all plugins (deactivate→activate) for a clean offline cold render. Set by
    /// [`Self::begin_wav_export`] (which sends `ReinitAllPlugins`); fired
    /// as `AudioCommand::ExportWav` on `AppEvent::PluginsReinitDone`. Tuple is
    /// `(path, range_frames, write_mod_sidecar)`.
    pub pending_export: Option<PendingExport>,
    /// 音声の書き出しのキャンセルが押された。`AudioCommand::CancelExport` が効かない間 (plugin の再初期化待ち・動画の
    /// 直前の書き出しの完了と行き違ったとき) に押された分を、次の区切りで畳むための印。
    pub export_cancel_requested: bool,
}

impl TransportState {
    /// 読み込み待ちで、アレンジへの録音の始まりを預かっている。
    #[must_use]
    pub fn waits_to_record(&self) -> bool {
        self.pending_play.is_some_and(|p| p.record)
    }

    /// 曲が進んでいるか。カウントインの間は再生中でも、曲の位置は止まっている。
    #[must_use]
    pub fn song_advances(&self) -> bool {
        self.is_playing && self.preroll_remaining == 0
    }

    /// 動画のファイルを書いている途中か (中止を伝えた後の、閉じて消すまでを含む)。
    #[must_use]
    pub fn is_writing_video(&self) -> bool {
        matches!(self.export_stage, Some(ExportStage::VideoRender { .. }))
            && self.export_worker.as_ref().is_none_or(|worker| !worker.is_finished())
    }

    /// 起動時の状態 (停止中、 ループ無し、 メーターは track 数ぶんの無音)。
    /// `track_peak_display` は曲の track 数に揃えた `(peak_l, peak_r)` の列。
    pub fn new(track_peak_display: Vec<(f32, f32)>) -> Self {
        Self {
            metronome_enabled: false,
            is_playing: false,
            preroll_remaining: 0,
            loop_region: common::model::LoopRegion::default(),
            playhead_beat: None,
            home_beat: None,
            panic_reinit_due: None,
            panic_release_pending: false,
            live: LiveReadouts { track_peak_display, ..LiveReadouts::default() },
            pending_play: None,
            cell_home: None,
            pending_render: None,
            export_stage: None,
            export_progress_at: None,
            export_cancel: None,
            export_worker: None,
            pending_video_export: None,
            screen_export_request: None,
            export_editors: Default::default(),
            export_note: None,
            export_temp_wav: None,
            pending_export: None,
            export_cancel_requested: false,
        }
    }
}
