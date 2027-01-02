//! S3b-1: AppData state group (UiPrefs)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。

/// 設定 window の左に並ぶカテゴリ (r.md #156)。並び順は [`Self::ALL`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsCategory {
    /// 既定 (保存された値が無い / 読めないとき)。
    #[default]
    Audio,
    /// MIDI 機器 (入力デバイス / コントローラー、`docs/plan_midi_devices_launchpad.md`)。
    Midi,
    Voicevox,
    /// プラグインのエディタの開き先。
    Plugins,
    Theme,
    /// トラック名から自動で付ける色。
    TrackColors,
}

impl SettingsCategory {
    /// 左の一覧に出す順。
    pub const ALL: [Self; 6] =
        [Self::Audio, Self::Midi, Self::Voicevox, Self::Plugins, Self::Theme, Self::TrackColors];

    /// 一覧と、ページの見出しに出す名前。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Audio => "オーディオ",
            Self::Midi => "MIDI",
            Self::Voicevox => "VOICEVOX",
            Self::Plugins => "プラグイン",
            Self::Theme => "テーマ",
            Self::TrackColors => "トラックの色",
        }
    }

    /// `app_config.json` と script の口で使う名前。
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Midi => "midi",
            Self::Voicevox => "voicevox",
            Self::Plugins => "plugins",
            Self::Theme => "theme",
            Self::TrackColors => "track_colors",
        }
    }

    /// [`Self::id`] の逆。知らない名前は `None` (保存値の読み込みは既定へ倒す)。
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }
}

#[derive(Debug)]
pub struct UiPrefs {
    /// docs/plan_video.md P4: video preview window の表示フラグ。 menu
    /// "View → Video Preview" / shortcut で toggle、 runner が毎フレーム
    /// この値を見て第二 winit::Window を create / destroy する。 false で
    /// 起動するので video import 前は preview は出ない (= MV 開始時は
    /// preview 不要、 user が import 後に明示的に開く)。
    pub preview_window_visible: bool,

    // -------- View state --------

    // -------- Grid snap state --------
    /// status bar の常駐メーター表示 on/off (app_config.json で永続化)。
    pub resource_monitor_enabled: bool,
    /// 詳細パネルの位置 (`None` = 右上)。
    pub resource_panel_pos: Option<[f32; 2]>,

    /// r.md #29: 編集履歴 window が開いているか (app_config で永続、 再起動を跨いで
    /// 復元)。 View メニュー / Ctrl+Alt+Z / Esc / ✕ で toggle。
    pub undo_history_open: bool,
    /// r.md #29: 編集履歴 window の位置・サイズ (app_config で永続)。 `None` =
    /// 未配置 (初回は既定の右上)。 drag / resize 確定時に更新して保存する。
    pub undo_history_rect: Option<daw_ui_renderer::Rect>,

    /// r.md #54: ラウドネスレポート window が開いているか (app_config で永続)。
    /// Tools メニュー / `Ctrl+L` / Esc / ✕ で toggle。
    pub loudness_report_open: bool,
    /// r.md #54: ラウドネスレポート window の位置・サイズ (app_config で永続)。
    pub loudness_report_rect: Option<daw_ui_renderer::Rect>,

    /// r.md #48: 設定 window が開いているか (app_config で永続)。
    /// Edit メニュー「設定...」 / Esc / ✕ で toggle。
    pub settings_open: bool,
    /// トラック名から自動で付ける色の表 (app_config で永続)。
    pub track_color_rules: crate::track_color_rules::TrackColorRules,
    /// プラグインのエディタを本体の中で開くか (既定。device ごとの選択が優先)。
    pub editors_in_main: bool,
    /// r.md #48: 設定 window の位置・サイズ (app_config で永続)。 `None` = 未配置。
    pub settings_rect: Option<daw_ui_renderer::Rect>,
    /// r.md #156: 設定 window で選んでいるカテゴリ (app_config で永続)。
    pub settings_category: SettingsCategory,

    /// サイドパネル (インスペクタ / マスターパネル) の見え方 (app_config で永続)。
    pub side: super::camera::SidePanels,
    /// カメラのショットを画面に当てている間の、元のサイドパネル。ある間の保存はこちらを書く。
    pub side_base: Option<super::camera::SidePanels>,
    /// 各メーターの設定 (右クリックメニューで変える、app_config で永続)。
    /// テレメトリスレッドの解析器へは `AppData::meter_control` 経由で渡る。
    pub meter_settings: crate::master_meter::settings::MeterSettings,

    /// r.md #75: VOICEVOX 歌唱合成の「塊」(= `/sing_frame_audio_query` 1 回) の長さ (秒)。
    /// 曲の内容ではなく **合成品質のつまみ**なのでプロジェクトではなく app_config に持つ。
    /// 読むときは `AppData::voicevox_chunk_secs()` (有効範囲へクランプ) を通す。
    pub voicevox_chunk_secs: f32,
    /// Global Sampler / MIDI Capture が溜める長さ (秒)。SSoT は `app_config.json`。
    pub sampler_seconds: u32,
    /// 出力の先読み (`AppConfig::render_ahead`)。daw_audio へは `AudioCommand::SetRenderAhead` で送る
    /// (`AppData::send_render_ahead`)。
    pub render_ahead: bool,
    /// Mixer の格子の行数 (`AppConfig::mixer_launcher_rows`、境目のドラッグで変える)。
    pub mixer_launcher_rows: u32,
    /// 映像トラックを本体の画面に重ねて描くか (`AppConfig::screen_overlay_visible`、
    /// `docs/plan_daw_screen_mv.md` P1)。runner が見て合成の資源を作る / 捨てる。
    pub screen_overlay_visible: bool,
    /// 画像 / Transform の大きさを変えるとき縦横比を保つか (`AppConfig::aspect_locked`)。配置編集のドラッグでは Shift で反対になる。
    pub aspect_locked: bool,
    /// 前回の書き出しの設定 (app_config で永続)。
    pub export: crate::app_config::ExportPrefs,

    /// 字幕のフォントを選ぶダイアログの位置 `[x, y]` (app_config で永続)。`None` = 画面中央。
    pub font_picker_pos: Option<[f32; 2]>,
    /// r.md #113: 仮想鍵盤ウィンドウの位置 (app_config で永続)。 `None` = 未配置
    /// (初回は画面中央下)。 サイズは固定なので rect の w / h は描画側が決める。
    pub virtual_keyboard_rect: Option<daw_ui_renderer::Rect>,
    /// r.md #113: 仮想鍵盤の下段 `Z` のピッチ (C 揃え、 app_config で永続)。
    pub virtual_keyboard_base_pitch: u8,
    /// r.md #113: 仮想鍵盤の打鍵ベロシティ `1..=127` (app_config で永続)。
    pub virtual_keyboard_velocity: u8,

    pub is_help_open: bool,

    /// r.md #60: ヘルプ > バージョン情報 (About) が開いているか。
    /// GPLv3 §0 の Appropriate Legal Notices を表示する画面。 `is_help_open` と同じく
    /// セッション内だけの状態で、 app_config には永続しない (起動のたびに開いても困る)。
    pub is_about_open: bool,

    /// per-user データディレクトリ (recent / recent_saved / recovery /
    /// window_state の永続化先、未保存プロジェクトの取り込み / Bounce キャッシュ =
    /// `crate::media_dest`) の **Single Source of Truth**。 対話起動は
    /// `AppDirs::production()` (= `~/.local/share/daw_01/`)、 `--script` / `--smoke-test` は
    /// `IsolatedAppDirs` の一時 root、 test は `AppDirs::under(tempdir)` か `None`。 `None` は
    /// 「永続化しない」 (未保存プロジェクトへは取り込めない) を意味し、 実ユーザー状態を
    /// 汚染しない (= dispatcher と同じ DI パターン)。
    pub app_dirs: Option<common::app_dirs::AppDirs>,
    /// 内蔵 FM シンセの自分の音色 (`app_dirs.fm4_presets_dir()` の写し。一覧を開く / 変えるたびに読み直す)。
    pub fm4_presets: Vec<crate::fm4_preset_store::UserPreset>,
    /// ブラウザの開閉 / 幅 / 場所 / コレクション / 試聴の設定 (app_config に保存)。
    pub browser: crate::state::browser::BrowserPrefs,
    /// 「最近開いたファイル」 (= Open ダイアログ / OpenRecent 経由で読み込んだ
    /// .daw)。 File メニュー「Open Recent ►」 に表示。 永続化先は
    /// `app_dirs.recent()` (= `~/.local/share/daw_01/recent.json`)。
    pub recent_files: crate::recent::RecentFiles,
    /// 「最近保存したファイル」 (= Save / Save As で書き込んだ先)。 File
    /// メニュー「Recently Saved ►」 に表示。 永続化先は
    /// `app_dirs.recent_saved()` (= `~/.local/share/daw_01/recent_saved.json`)。
    /// 開いた履歴と分離して「保存先だけ覚えておく」 UX を提供する。
    pub recent_saved: crate::recent::RecentFiles,



    // ---- クリップランチャー (r.md #87、`docs/plan_rmd_87_clip_launcher.md`) ----
    // どれも「見方の都合」なので dirty は立てない (`project_dirty_flag_rule`)。
    // 曲の一部 (列・セル・主導権) は `Song` 側に居る。永続は `ViewState` の
    // 同名 field。
    /// **オートメーションをクリップに追従させるか**
    /// (`docs/plan_range_selection.md` §5)。 Cubase の *Automation Follows Events* /
    /// REAPER の *Move envelope points with media items* に相当し、アレンジャー上部の
    /// Snap toolbar にトグルとして常時出る。既定 ON。
    ///
    /// **効くのは編集だけ** — 範囲のハイライトは常に「ドラッグが実際に横切った行」で、
    /// この設定では変わらない。ON のとき、トラック行に掛かった範囲への Delete / Cut /
    /// Copy / 移動 / Duplicate / `J` が、**閉じているレーンも含めて**そのトラックの
    /// automation に同じ範囲で適用される。オートメーションレーン行を直接選んだ場合は
    /// 設定に関係なくその automation だけが対象。
    pub automation_follows_clips: bool,
}
