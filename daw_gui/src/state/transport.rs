//! S3b-1: AppData state group (TransportState)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。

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

/// plugin の読み込み (と plugin state の往復) が確定するのを待ってから始めるオフライン描画
/// ([`TransportState::pending_render`]、門は `AppData::offline_render_must_wait`)。
///
/// 再生の A7 ([`TransportState::pending_play`]) と同じ規則: 読み込み中の plugin は engine で鳴らない (トラックごと
/// グラフから外れるか素通し、r.md #131) ので、そのまま焼くとその plugin の音が入らない。要求は **入口の引数** として持ち、読み込みが
/// 確定したら同じ入口から始め直す (対象が消えていないか / 音声エンジンがあるか、の入口の検査も通り直す)。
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
    /// 前段が書いた音声 (隣に sidecar)。`None` = 映像だけ。
    pub audio_wav: Option<std::path::PathBuf>,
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

/// r.md #129 (§11.1): GR を出す内蔵 device の GR 表示値 (**正の減衰量 dB**)。
///
/// 読み手 (Rack 行 / Par / Mixer 帯 / マスターパネル) は device id で引く。engine の GR 面は
/// compile 順の slot だが、ポーラが id 昇順に並べて送り、ここも id 昇順で持って二分探索する
/// (位置で引かない、不変条件 1)。
#[derive(Debug, Default)]
pub struct NativeGrDisplay {
    /// `(device id, 減衰量 dB)`、id 昇順。
    entries: Vec<(u64, f32)>,
}

impl NativeGrDisplay {
    /// `id` の減衰量 (dB、無ければ 0)。
    #[must_use]
    pub fn get(&self, id: u64) -> f32 {
        self.entries.binary_search_by_key(&id, |e| e.0).map_or(0.0, |i| self.entries[i].1)
    }

    /// GR 面の 1 tick (`(device id, GR dB (0 以下))`、**id 昇順**) を取り込む。面にある id は peak と同じ
    /// release 弾道で更新 (新しい id はその値で追加) し、面に無い id は 0 へ減衰させて表示解像度で 0 に
    /// なったら捨てる (処理されなくなった device の値が残らない)。どちらも id 昇順なので 1 回のマージ走査。
    pub fn update(&mut self, plane: &[(u64, f32)], release: f32) {
        debug_assert!(plane.windows(2).all(|w| w[0].0 < w[1].0), "GR 面は id 昇順で渡す (ポーラが並べる)");
        let steps = crate::handler::activity::METER_STEPS;
        let settled = |v: f32| crate::handler::activity::quantize(v / common::model::GR_METER_RANGE_DB, steps) == 0;
        let reduction = |gr_db: f32| (-gr_db).max(0.0);
        let old = std::mem::take(&mut self.entries);
        let mut merged = Vec::with_capacity(old.len().max(plane.len()));
        let (mut i, mut j) = (0, 0);
        loop {
            match (old.get(i).copied(), plane.get(j).copied()) {
                (Some((id, v)), Some((pid, gr_db))) if id == pid => {
                    merged.push((id, common::meter::update_peak(v, reduction(gr_db), release)));
                    i += 1;
                    j += 1;
                }
                (Some((id, v)), p) if p.is_none_or(|(pid, _)| id < pid) => {
                    let v = common::meter::update_peak(v, 0.0, release);
                    if !settled(v) {
                        merged.push((id, v));
                    }
                    i += 1;
                }
                (_, Some((pid, gr_db))) => {
                    merged.push((pid, reduction(gr_db)));
                    j += 1;
                }
                // 両方を読み切った (`(Some, None)` は 2 本目の腕が取る)。
                (_, None) => break,
            }
        }
        self.entries = merged;
    }

    /// `(device id, 減衰量 dB)` を id 昇順に。
    pub fn iter(&self) -> impl Iterator<Item = (u64, f32)> + '_ {
        self.entries.iter().copied()
    }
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
    /// r.md #50: マスター出力の全メーター表示状態。テレメトリスレッドの
    /// `MasterAnalyzer` が `MasterMeterTick` で毎ティック更新する。
    ///
    /// 旧 `peak_l_display` / `peak_r_display` / `peak_*_norm` はここに吸収した
    /// (ピークだけ別経路で持つと「同じ音なのに値が違う」を作るため — 計測は
    /// 解析器 1 か所が SSoT)。
    pub master_meter: crate::master_meter::MasterMeterSnapshot,

    // -------- Mixer --------
    /// mixer strip のメーター表示値 `(peak L, peak R)`。書き手は `on_track_peaks_tick` の 1 か所。
    pub track_peak_display: Vec<(f32, f32)>,
    /// r.md #129 (§11.1): GR を出す内蔵 device (Comp / Bus Comp) の GR 表示値 (device id キー)。
    pub native_gr: NativeGrDisplay,
    /// master のフェーダー後 Limiter の GR 表示値 (**正の減衰量 dB**、peak と同じ release 弾道)。
    pub master_limiter_gr: f32,
    /// r.md #129 (§11.2): EQ Par の背後に描くスペクトラム (device id → 768 帯の `display_db`)。
    /// アクティブなタブの `DeviceSpectrumTick` だけが書く。session-only。
    pub device_spectra: std::collections::HashMap<u64, std::sync::Arc<[f32]>>,
    /// `device_spectra` の中身を表示解像度で量子化したダイジェスト (ポーラが作る)。`device_spectra` と
    /// 同じ tick で書き、tick の再描画判定の指紋 (`tick_visual_fingerprint`) に混ぜる。
    pub device_spectra_digest: u64,
    /// docs/plan_modulation.md §4.2 / r.md #89: audio engine が publish した
    /// 変調値面 (**`ModSource::id` キー** — SSoT は `common/src/mod_plane.rs`)。
    /// ~30Hz の `ModScalarsTick` ごとに差し替わり、compose 経路が
    /// `ModPlane::scalar(id)` で引く。
    pub mod_plane: common::mod_plane::ModPlane,
    /// r.md #117: engine が publish した track ごとの鳴っているボイス `(track id, voice)`。
    /// ~30Hz の `TrackVoicesTick` ごとに差し替わり、 変調ラックが `Note` 起点ソースの
    /// カーソルをボイスごとに描くのに使う。
    pub track_voices: Vec<(u32, common::audio_bridge::VoiceSnapshot)>,
    /// `start_transport` が読み込み待ち (`pending_plugin_loads` / asset decode) で queue した
    /// 再生要求。 `Some(どこから)` の間は、読み込みと decode が揃った event の終わりに
    /// `resume_after_plugin_loads` が再発火する。
    pub pending_play: Option<PlayFrom>,
    /// plugin の読み込みが確定するのを待っているオフライン描画 ([`PendingRender`])。同時に 1 つ (engine の offline
    /// render は 1 本なので、待っている間はほかの描画を始めない)。読み込みが全部確定した event の終わりに
    /// `resume_after_plugin_loads` が入口から始め直す。
    pub pending_render: Option<PendingRender>,
    /// queue された要求が「録音の開始」だったか、だとすれば count-in の長さ
    /// (samples、`0` = count-in 無し)。 録音開始が読み込み待ちで queue された
    /// とき、再発火でも録音と count-in を落とさないために覚えておく (r.md #51)。
    /// `None` = ただの再生。
    pub pending_play_record: Option<u64>,
    /// queue された再生要求に付いていた「セルをこの拍から」 (ピアノロール / Automation Editor の `f`、
    /// 値はセルとセル内の拍)。 `Play` より先に engine へ送ると、再生開始の撃ち直し (reseed) が
    /// 位相を捨ててセルを頭から鳴らすので、再発火した `Play` の後に送る
    /// (`fire_pending_play`)。 `None` = ただの再生。
    pub pending_play_cell_from: Option<(crate::event_launcher::LauncherCellKey, f64)>,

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
    /// 1 ステップ video export 中、 音声レンダリング完了待ちの後段。
    /// export ダイアログで mp4 を選ぶ → 音声を temp WAV へ自動レンダリング →
    /// `ExportWavComplete` でこの設定の video export（+ WAV mux）を開始する。
    /// `None` = 音声レンダリング待ちでない。
    pub pending_video_export: Option<PendingVideoExport>,
    /// 画面ごとの書き出しの要求 (runner が拾うまで)。
    pub screen_export_request: Option<ScreenExportRequest>,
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
            master_meter: crate::master_meter::MasterMeterSnapshot::default(),
            track_peak_display,
            native_gr: NativeGrDisplay::default(),
            master_limiter_gr: 0.0,
            device_spectra: std::collections::HashMap::new(),
            device_spectra_digest: 0,
            mod_plane: common::mod_plane::ModPlane::default(),
            track_voices: Vec::new(),
            pending_play: None,
            pending_play_record: None,
            pending_play_cell_from: None,
            pending_render: None,
            export_stage: None,
            export_progress_at: None,
            export_cancel: None,
            pending_video_export: None,
            screen_export_request: None,
            export_note: None,
            export_temp_wav: None,
            pending_export: None,
            export_cancel_requested: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NativeGrDisplay;

    /// r.md #49: `DeviceSpectrumTick` は tick 扱い (中身が変わらなければ再描画しない) なので、スペクトラムの
    /// 表示の変化は指紋に入っていなければならない (入っていないと動いているスペクトラムが凍る)。別タブの tick は
    /// 取り込まないので指紋も動かない。
    #[test]
    fn device_spectrum_ticks_move_the_redraw_fingerprint_only_when_the_display_changes() {
        use crate::app::AppEvent;
        let mut app = crate::test_support::headless_app();
        let project = app.cur.key;
        let tick = |app: &mut crate::app::AppData, project, visual_digest| {
            let spectra = vec![(7, std::sync::Arc::from(vec![-20.0_f32; 4]))];
            app.handle_event(AppEvent::DeviceSpectrumTick { project, spectra, visual_digest });
            app.tick_visual_fingerprint()
        };
        let first = tick(&mut app, project, 1);
        assert_eq!(tick(&mut app, project, 1), first, "同じ表示の tick は指紋を動かさない");
        assert_ne!(tick(&mut app, project, 2), first, "表示が変われば再描画する");
        let now = app.tick_visual_fingerprint();
        let other = common::protocol::ProjectKey(project.0.wrapping_add(1));
        assert_eq!(tick(&mut app, other, 3), now, "別タブの tick は取り込まない");
    }

    /// 1 tick で「面にある id の更新 / 間に挟まる新しい id の追加 / 面から消えた id の減衰と破棄」が混ざっても、
    /// id 昇順のまま正しい id に効く (マージ走査の取り違えが無い)。
    #[test]
    fn gr_display_merges_a_sorted_plane_into_sorted_entries() {
        let mut d = NativeGrDisplay::default();
        d.update(&[(10, -6.0), (30, -3.0)], 0.5);
        d.update(&[(20, -4.0), (30, -9.0), (40, -1.0)], 0.5);
        let ids: Vec<u64> = d.iter().map(|e| e.0).collect();
        assert_eq!(ids, [10, 20, 30, 40], "減衰中の 10 は残り、20 / 40 が順序どおりに入る");
        assert!(d.get(10) > 0.0 && d.get(10) < 6.0, "面から消えた 10 は減衰する: {}", d.get(10));
        assert_eq!(d.get(20), 4.0, "新しい id はその値");
        assert!(d.get(30) >= 9.0, "深くなった 30 は即座に追従する: {}", d.get(30));
        assert_eq!(d.get(40), 1.0);
        for _ in 0..200 {
            d.update(&[(30, 0.0)], 0.5);
        }
        assert_eq!(d.iter().map(|e| e.0).collect::<Vec<_>>(), [30], "0 に収束した id は捨て、面にある id は残す");
    }
}
