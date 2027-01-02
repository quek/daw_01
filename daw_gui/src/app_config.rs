//! プロジェクト (Song) 非依存の、 アプリ全体の永続化設定 —
//! `~/.local/share/daw_01/app_config.json`。 現状は resource monitor の常駐
//! 表示 on/off のみ。 `window_state` と同じ load/save 流儀だが、 設定は常に
//! 有効値が欲しいので load 失敗は `Option` でなく `Default` で吸収する。

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::app_types::FileDialogKind;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// status bar のリソースモニター常駐表示を出すか。 default = true。
    pub resource_monitor_enabled: bool,
    /// resource monitor の詳細パネルの位置 `[x, y]` (`None` = 未配置)。
    pub resource_panel_pos: Option<[f32; 2]>,
    /// **オートメーションをクリップに追従させるか** (`docs/plan_range_selection.md` §5)。
    /// プロジェクトではなく**この人の作業のしかた**なのでアプリ設定側に持つ
    /// (Cubase の *Automation Follows Events* も環境設定)。 default = true。
    pub automation_follows_clips: bool,
    /// r.md #29: 編集履歴 window が開いているか (再起動を跨いで復元)。 default = false。
    pub undo_history_open: bool,
    /// r.md #29: 編集履歴 window の位置・サイズ `[x, y, w, h]` (px)。 `None` =
    /// 未配置 (初回は既定の右上に出す)。 drag / resize 確定時に保存する。
    pub undo_history_rect: Option<[f32; 4]>,
    /// r.md #48: 選択中テーマの id (組込みは `theme::BUILTIN_THEMES`、ユーザーテーマはファイル名)。
    /// **パレットの実体ではなく id を保存する** — テーマファイルを編集したら次回起動で
    /// その内容が反映されるべきで、色を焼き込むと SSoT が二重化するため。
    /// id のテーマが見つからないときは既定テーマにフォールバックする。
    pub theme: String,
    /// r.md #48: 設定 window が開いているか (再起動を跨いで復元)。
    pub settings_open: bool,
    /// プラグインのエディタを本体の中で開くか。保存名が違うのは、既定が「別の窓」だった間に書かれた値を読まないため。
    #[serde(rename = "open_editors_in_main")]
    pub editors_in_main: bool,
    /// r.md #48: 設定 window の位置・サイズ `[x, y, w, h]` (px)。 `None` = 未配置。
    pub settings_rect: Option<[f32; 4]>,
    /// r.md #156: 設定 window で選んでいるカテゴリ ([`crate::state::SettingsCategory::id`])。
    /// **名前で保存する** — 知らない名前 (新しい版が足したカテゴリ) は既定のカテゴリへ倒すだけで、
    /// 設定ファイル全体の読み込みを失敗させない。
    pub settings_category: String,
    /// r.md #50: 画面右端のマスターパネルを出すか。 default = true
    /// (「常に音を視覚的にも確認できるように」が要求なので既定で見えている)。
    pub master_panel_open: bool,
    /// マスターパネルの幅 (px)。
    pub master_panel_w: f32,
    /// マスターパネルのセクション高さ配分 (MASTER / スペクトラム / オシロ / ゴニオ)。
    pub master_panel_sections: [f32; 4],
    /// メーター設定 (各メーターの右クリックメニューで変える)。
    pub meter: crate::master_meter::settings::MeterSettings,
    /// r.md #158: 画面左のトラックインスペクタを出すか。default = true。
    pub inspector_open: bool,
    /// r.md #158: トラックインスペクタの幅 (px)。`load` が有効範囲へクランプする。
    pub inspector_w: f32,
    /// r.md #54: ラウドネスレポート window が開いているか (再起動を跨いで復元)。
    pub loudness_report_open: bool,
    /// r.md #54: ラウドネスレポート window の位置・サイズ `[x, y, w, h]` (px)。
    pub loudness_report_rect: Option<[f32; 4]>,
    /// r.md #75: VOICEVOX 歌唱合成の「塊」(= `/sing_frame_audio_query` 1 回) の長さ (秒)。
    /// 曲の内容ではなく **合成品質のつまみ**なのでプロジェクトには保存しない。
    /// 既定 60 秒 (`DEFAULT_CHUNK_SECS`)。
    /// `load` が必ず有効範囲へクランプする (壊れた / 手書きの値で engine を落とさない)。
    pub voicevox_chunk_secs: f32,
    /// Global Sampler / MIDI Capture が溜める長さ (秒、`docs/plan_global_sampler.md` Q7)。
    /// 曲の内容ではなく「この人の作業のしかた」なので app_config。`load` でクランプ。
    pub sampler_seconds: u32,
    /// r.md #113: 仮想鍵盤ウィンドウの位置 `[x, y]` (px)。 `None` = 未配置。
    /// 開閉は保存しない (起動時は常に閉)。
    pub virtual_keyboard_pos: Option<[f32; 2]>,
    /// 字幕のフォントを選ぶダイアログの位置 `[x, y]` (px)。`None` = 画面中央。
    pub font_picker_pos: Option<[f32; 2]>,
    /// r.md #113: 仮想鍵盤の下段 `Z` のピッチ (C 揃え)。 `load` で範囲に畳む。
    pub virtual_keyboard_base_pitch: u8,
    /// r.md #113: 仮想鍵盤の打鍵ベロシティ `1..=127`。 `load` で範囲に畳む。
    pub virtual_keyboard_velocity: u8,
    /// 出力の先読み (各トラックを約 0.1 秒先まで描き溜め、CPU を使い切っても音切れしないようにする)。
    /// 曲ではなく **この PC の処理能力への対処** なので app_config。default = true。
    pub render_ahead: bool,
    /// r.md #156: 開きたいオーディオデバイス (ドライバーの種類・デバイス・レート・バッファ・ch)。曲ではなく
    /// **この PC の機材** なので app_config。default = OS 標準の既定デバイス。保存したデバイスが見つからない /
    /// 開けないときは OS 標準の既定デバイスへ戻して動かすが、この値は変えない (つなぎ直せば元に戻る)。
    pub audio_device: common::audio_device::AudioDeviceConfig,
    /// OFF にした MIDI 入力デバイスのポート名 (`docs/plan_midi_devices_launchpad.md`)。**OFF だけを保存する** —
    /// 新しくつないだ機器は ON で始まる (挿せば効く)。曲ではなく **この PC の機材** なので app_config。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub midi_inputs_off: Vec<String>,
    /// セッションの操作に使わないことにしたコントローラー (DAW 用の入力ポート名)。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub midi_controllers_off: Vec<String>,
    /// Mixer の格子の行数 (境目のドラッグで変える、`docs/plan_midi_devices_launchpad.md` Q6)。「この人の画面の
    /// 使い方」なので app_config。`load` が範囲に畳む。
    pub mixer_launcher_rows: u32,
    /// 映像トラックを本体の画面に重ねて描くか (`docs/plan_daw_screen_mv.md` P1)。default = false。
    pub screen_overlay_visible: bool,
    /// 画像 / Transform の大きさを変えるとき縦横比を保つか (インスペクタの「縦横比 固定」)。default = true。
    pub aspect_locked: bool,
    /// 前回の書き出しの設定。
    pub export: ExportPrefs,
    /// トラック名に合わせて色を付けるか (`track_color_rules`)。default = true。
    pub track_colors_by_name: bool,
    /// 名前と色の表。`None` = はじめの表のまま。
    pub track_color_rules: Option<Vec<crate::track_color_rules::ColorRule>>,
    /// ブラウザの開閉 / 幅 / 場所 / コレクション / 試聴の設定。`load` が範囲に畳む。
    pub browser: crate::state::browser::BrowserPrefs,
}

/// 書き出しの画面が次に開くときの初期値。どの曲でも同じ所へ同じ形で書き出すことが多いので、曲ではなくアプリ設定に持つ。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportPrefs {
    /// 動画の形。`None` = まだ書き出していない (曲の値を使う)。
    pub video: Option<VideoFormat>,
    /// 保存先のフォルダ。
    pub video_dir: Option<PathBuf>,
    pub wav_dir: Option<PathBuf>,
    pub midi_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VideoFormat {
    pub resolution: (u32, u32),
    pub framerate: f32,
}

impl ExportPrefs {
    /// `kind` の選択で前に選んだフォルダ。覚えない種類なら `None`。
    pub fn dir_mut(&mut self, kind: &FileDialogKind) -> Option<&mut Option<PathBuf>> {
        match kind {
            FileDialogKind::ExportMp4 { .. } => Some(&mut self.video_dir),
            FileDialogKind::ExportWav { .. } => Some(&mut self.wav_dir),
            FileDialogKind::ExportMidi => Some(&mut self.midi_dir),
            _ => None,
        }
    }
}

impl AppConfig {
    /// 読み込んだサイドパネルの見え方 (範囲は load 側でクランプ済み)。
    #[must_use]
    pub fn side_panels(&self) -> crate::state::camera::SidePanels {
        crate::state::camera::SidePanels {
            inspector_open: self.inspector_open,
            inspector_w: self.inspector_w,
            master_panel_open: self.master_panel_open,
            master_panel_w: self.master_panel_w,
            master_panel_sections: self.master_panel_sections,
        }
    }

    /// 現在の UI 設定 (`UiPrefs`) と選択中テーマ id から保存用の設定を組む。
    ///
    /// **網羅的な struct literal** なので、field を足したらここも必ず埋まる
    /// (埋め忘れでビルドが通らない = 保存漏れが起きない)。組み立てを `AppConfig` の
    /// 定義の隣に置くのは、「何を永続するか」がこの型の関心だから (呼び出し側の
    /// `persist_app_config` は保存先の解決とエラー処理だけを持つ)。
    ///
    /// テーマは **id だけ**保存する (色を焼き込むとテーマファイルを編集しても
    /// 反映されず SSoT が二重化する。r.md #48)。
    ///
    /// オーディオデバイスの設定は `AppData::audio_device` が持つ (r.md #156) ので、同じく引数で受ける。
    /// MIDI 機器の OFF も同じく `AppData::midi` が持つ。
    ///
    /// カメラのショットを画面に当てている間は、サイドパネルだけ元の値を書く。
    #[must_use]
    pub fn from_prefs(
        prefs: &crate::state::UiPrefs,
        theme_id: String,
        audio_device: common::audio_device::AudioDeviceConfig,
        midi: &crate::midi::hub::Disabled,
    ) -> Self {
        let side = prefs.side_base.unwrap_or(prefs.side);
        Self {
            resource_monitor_enabled: prefs.resource_monitor_enabled,
            resource_panel_pos: prefs.resource_panel_pos,
            font_picker_pos: prefs.font_picker_pos,
            automation_follows_clips: prefs.automation_follows_clips,
            undo_history_open: prefs.undo_history_open,
            undo_history_rect: prefs.undo_history_rect.map(|r| [r.x, r.y, r.w, r.h]),
            theme: theme_id,
            settings_open: prefs.settings_open,
            editors_in_main: prefs.editors_in_main,
            settings_rect: prefs.settings_rect.map(|r| [r.x, r.y, r.w, r.h]),
            settings_category: prefs.settings_category.id().to_string(),
            // r.md #50: マスターパネルの見え方は「この人の画面の使い方」なので
            // プロジェクト (`ViewState`) ではなくアプリ設定側に持つ。
            master_panel_open: side.master_panel_open,
            master_panel_w: side.master_panel_w,
            master_panel_sections: side.master_panel_sections,
            meter: prefs.meter_settings,
            // r.md #158: インスペクタの見え方も「この人の画面の使い方」側。
            inspector_open: side.inspector_open,
            inspector_w: side.inspector_w,
            // r.md #54: レポート window の開閉と位置も「画面の使い方」側。
            loudness_report_open: prefs.loudness_report_open,
            loudness_report_rect: prefs.loudness_report_rect.map(|r| [r.x, r.y, r.w, r.h]),
            // r.md #75: 合成の塊の長さ (秒) も「この人の作業のしかた」側。
            voicevox_chunk_secs: prefs.voicevox_chunk_secs,
            sampler_seconds: prefs.sampler_seconds,
            // r.md #113: 仮想鍵盤の位置 / オクターブ / ベロシティも「作業のしかた」側。
            virtual_keyboard_pos: prefs.virtual_keyboard_rect.map(|r| [r.x, r.y]),
            virtual_keyboard_base_pitch: prefs.virtual_keyboard_base_pitch,
            virtual_keyboard_velocity: prefs.virtual_keyboard_velocity,
            render_ahead: prefs.render_ahead,
            audio_device,
            midi_inputs_off: midi.inputs.iter().cloned().collect(),
            midi_controllers_off: midi.controllers.iter().cloned().collect(),
            mixer_launcher_rows: prefs.mixer_launcher_rows,
            screen_overlay_visible: prefs.screen_overlay_visible,
            aspect_locked: prefs.aspect_locked,
            export: prefs.export.clone(),
            track_colors_by_name: prefs.track_color_rules.enabled,
            track_color_rules: prefs.track_color_rules.to_saved(),
            browser: prefs.browser.clone(),
        }
    }

    /// 保存してある、名前から色を決める表。
    #[must_use]
    pub fn track_color_rules(&self) -> crate::track_color_rules::TrackColorRules {
        crate::track_color_rules::TrackColorRules::new(self.track_colors_by_name, self.track_color_rules.clone())
    }

    /// 保存してある MIDI 機器の OFF。
    #[must_use]
    pub fn midi_disabled(&self) -> crate::midi::hub::Disabled {
        crate::midi::hub::Disabled {
            inputs: self.midi_inputs_off.iter().cloned().collect(),
            controllers: self.midi_controllers_off.iter().cloned().collect(),
        }
    }
}

/// 既定値はここだけに書く — 型に付けた `#[serde(default)]` が、ファイルに無い field を
/// この値で埋める (旧版の設定ファイルを読んでも新しい field が既定値で始まる)。
impl Default for AppConfig {
    fn default() -> Self {
        Self {
            resource_monitor_enabled: true,
            resource_panel_pos: None,
            automation_follows_clips: true,
            undo_history_open: false,
            undo_history_rect: None,
            theme: crate::theme::DEFAULT_THEME_ID.to_string(),
            settings_open: false,
            editors_in_main: true,
            settings_rect: None,
            settings_category: String::new(),
            master_panel_open: true,
            master_panel_w: 300.0,
            // MASTER (フェーダー + ラウドネス) を厚めに、残りを均等に。
            master_panel_sections: [0.34, 0.24, 0.18, 0.24],
            meter: crate::master_meter::settings::MeterSettings::default(),
            inspector_open: true,
            inspector_w: crate::handler::inspector_view::INSPECTOR_DEFAULT_W,
            loudness_report_open: false,
            loudness_report_rect: None,
            voicevox_chunk_secs: common::voicevox_phrase::DEFAULT_CHUNK_SECS,
            sampler_seconds: common::sampler_ring::DEFAULT_SECONDS,
            virtual_keyboard_pos: None,
            font_picker_pos: None,
            virtual_keyboard_base_pitch: crate::virtual_keyboard::DEFAULT_BASE_PITCH,
            virtual_keyboard_velocity: crate::virtual_keyboard::DEFAULT_VELOCITY,
            render_ahead: true,
            audio_device: common::audio_device::AudioDeviceConfig::default(),
            midi_inputs_off: Vec::new(),
            midi_controllers_off: Vec::new(),
            mixer_launcher_rows: crate::view::mixer_launcher::DEFAULT_ROWS,
            screen_overlay_visible: false,
            aspect_locked: true,
            export: ExportPrefs::default(),
            track_colors_by_name: true,
            track_color_rules: None,
            browser: crate::state::browser::BrowserPrefs::default(),
        }
    }
}

/// いまは無いドライバー (`"Asio"`) を選んだまま保存された設定は、音の設定だけを既定に戻して読む (そのデバイス用の
/// ch やバッファサイズを OS 標準のデバイスに当てない。ほかの設定は残す)。
fn parse(text: &str) -> serde_json::Result<AppConfig> {
    let mut json: serde_json::Value = serde_json::from_str(text)?;
    if json.pointer("/audio_device/driver").is_some_and(|d| d == "Asio")
        && let Some(root) = json.as_object_mut()
    {
        root.remove("audio_device");
    }
    serde_json::from_value(json)
}

/// ファイルが無い / 読めない / parse 失敗なら `Default` を返す (常に有効な設定)。
///
/// 値域を持つ設定はここで必ずクランプする — 手書きや旧バージョンの
/// `app_config.json` に 5 秒 / 9999 秒が入っていても、VOICEVOX engine を
/// 落とさないため (r.md #75)。
pub fn load(path: impl AsRef<Path>) -> AppConfig {
    let Ok(text) = std::fs::read_to_string(path.as_ref()) else {
        return AppConfig::default();
    };
    if text.trim().is_empty() {
        return AppConfig::default();
    }
    let mut cfg = parse(&text).unwrap_or_default();
    cfg.voicevox_chunk_secs = cfg.voicevox_chunk_secs.clamp(
        common::voicevox_phrase::MIN_CHUNK_SECS,
        common::voicevox_phrase::MAX_CHUNK_SECS,
    );
    cfg.sampler_seconds = cfg.sampler_seconds.clamp(1, common::sampler_ring::MAX_SECONDS);
    // r.md #113: 手書きの値でも鍵盤の範囲 (C 揃え / 1..=127) に畳む。
    cfg.virtual_keyboard_base_pitch =
        (cfg.virtual_keyboard_base_pitch.min(crate::virtual_keyboard::MAX_BASE_PITCH) / 12) * 12;
    cfg.virtual_keyboard_velocity = cfg.virtual_keyboard_velocity.clamp(1, 127);
    // r.md #158: 手書き / 壊れた幅でもインスペクタの範囲に畳む (NaN は既定幅へ)。
    cfg.inspector_w = crate::handler::inspector_view::clamp_inspector_w(cfg.inspector_w);
    cfg.browser.sanitize();
    cfg.mixer_launcher_rows = cfg.mixer_launcher_rows.clamp(1, crate::view::mixer_launcher::MAX_ROWS);
    cfg
}

pub fn save(path: impl AsRef<Path>, config: &AppConfig) -> Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(config)?;
    // 書き込み途中で落ちても前の設定が残るように (空 / 途中までの JSON を最終名に出さない)。
    common::atomic_file::write_replace(path, text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn save_load_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("app_config.json");
        let cfg = AppConfig {
            resource_monitor_enabled: false,
            resource_panel_pos: Some([50.0, 60.0]),
            automation_follows_clips: false,
            undo_history_open: true,
            undo_history_rect: Some([10.0, 20.0, 260.0, 360.0]),
            theme: "light".to_string(),
            settings_open: true,
            editors_in_main: false,
            settings_rect: Some([1.0, 2.0, 300.0, 400.0]),
            settings_category: "theme".to_string(),
            master_panel_open: false,
            master_panel_w: 412.0,
            master_panel_sections: [0.4, 0.2, 0.2, 0.2],
            meter: crate::master_meter::settings::MeterSettings {
                loudness_target_lufs: -23.0,
                loudness_true_peak_ceiling_dbtp: -2.0,
                ..Default::default()
            },
            inspector_open: false,
            inspector_w: 480.0,
            loudness_report_open: true,
            loudness_report_rect: Some([5.0, 6.0, 720.0, 500.0]),
            voicevox_chunk_secs: 45.0,
            sampler_seconds: 60,
            virtual_keyboard_pos: Some([30.0, 40.0]),
            font_picker_pos: Some([50.0, 60.0]),
            virtual_keyboard_base_pitch: 60,
            virtual_keyboard_velocity: 80,
            render_ahead: false,
            audio_device: common::audio_device::AudioDeviceConfig {
                system_output: Some(common::audio_device::AudioDeviceRef {
                    id: "pipewire:some-node".into(),
                    name: "Some Output".into(),
                }),
                buffer_frames: Some(256),
                ..Default::default()
            },
            midi_inputs_off: vec!["ESI MIDIMATE eX".into()],
            midi_controllers_off: Vec::new(),
            mixer_launcher_rows: 5,
            screen_overlay_visible: true,
            aspect_locked: false,
            export: ExportPrefs {
                video: Some(VideoFormat { resolution: (1080, 1920), framerate: 60.0 }),
                video_dir: Some("/videos".into()),
                wav_dir: Some("/music".into()),
                midi_dir: None,
            },
            track_colors_by_name: false,
            track_color_rules: Some(vec![crate::track_color_rules::ColorRule { words: "笛".into(), color: [0.1, 0.2, 0.3] }]),
            browser: crate::state::browser::BrowserPrefs { open: true, places: vec!["/samples".into()], ..Default::default() },
        };
        save(&path, &cfg).unwrap();
        let loaded = load(&path);
        assert!(!loaded.resource_monitor_enabled);
        assert_eq!(loaded.resource_panel_pos, Some([50.0, 60.0]));
        assert!(loaded.undo_history_open);
        assert_eq!(loaded.undo_history_rect, Some([10.0, 20.0, 260.0, 360.0]));
        assert_eq!(loaded.theme, "light");
        assert!(loaded.settings_open);
        assert!(!loaded.editors_in_main);
        assert_eq!(loaded.settings_rect, Some([1.0, 2.0, 300.0, 400.0]));
        assert_eq!(loaded.settings_category, "theme");
        assert!(!loaded.master_panel_open);
        assert_eq!(loaded.master_panel_w, 412.0);
        assert_eq!(loaded.master_panel_sections, [0.4, 0.2, 0.2, 0.2]);
        assert_eq!(loaded.meter.loudness_target_lufs, -23.0);
        assert_eq!(loaded.meter.loudness_true_peak_ceiling_dbtp, -2.0);
        assert!(!loaded.inspector_open);
        assert_eq!(loaded.inspector_w, 480.0);
        assert!(loaded.loudness_report_open);
        assert_eq!(loaded.loudness_report_rect, Some([5.0, 6.0, 720.0, 500.0]));
        assert_eq!(loaded.voicevox_chunk_secs, 45.0);
        assert_eq!(loaded.virtual_keyboard_pos, Some([30.0, 40.0]));
        assert_eq!(loaded.font_picker_pos, Some([50.0, 60.0]));
        assert_eq!(loaded.virtual_keyboard_base_pitch, 60);
        assert_eq!(loaded.virtual_keyboard_velocity, 80);
        assert!(!loaded.render_ahead);
        assert_eq!(loaded.audio_device, cfg.audio_device);
        assert!(!loaded.track_colors_by_name);
        assert_eq!(loaded.track_color_rules, cfg.track_color_rules);
        assert_eq!(loaded.browser, cfg.browser);
    }

    /// r.md #113: 手書きの `app_config.json` で C 揃えでない / 範囲外の鍵盤設定が来ても
    /// 鍵盤の範囲に畳む (最高音が 127 を超えない、 ベロシティ 0 で無音にならない)。
    #[test]
    fn load_clamps_virtual_keyboard_settings() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("app_config.json");
        std::fs::write(
            &path,
            r#"{"virtual_keyboard_base_pitch": 127, "virtual_keyboard_velocity": 0}"#,
        )
        .unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.virtual_keyboard_base_pitch, crate::virtual_keyboard::MAX_BASE_PITCH);
        assert_eq!(loaded.virtual_keyboard_velocity, 1);
        std::fs::write(&path, r#"{"virtual_keyboard_base_pitch": 50}"#).unwrap();
        assert_eq!(load(&path).virtual_keyboard_base_pitch, 48, "C 揃えに切り下げる");
    }

    #[test]
    fn load_resets_only_the_audio_device_saved_with_a_removed_driver() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("app_config.json");
        std::fs::write(
            &path,
            r#"{"theme": "light", "audio_device": {"driver": "Asio", "asio_driver": {"id": "x", "name": "x"},
                "output_first_channel": 2, "buffer_frames": 64}}"#,
        )
        .unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.theme, "light");
        assert_eq!(loaded.audio_device, common::audio_device::AudioDeviceConfig::default());
    }

    /// r.md #158: 手書き / 壊れたインスペクタの幅は範囲に畳み、欠落は既定 (表示・既定幅)。
    #[test]
    fn load_clamps_inspector_width() {
        use crate::handler::inspector_view::{INSPECTOR_DEFAULT_W, INSPECTOR_MAX_W, INSPECTOR_MIN_W};
        let dir = tempdir().unwrap();
        let path = dir.path().join("app_config.json");
        std::fs::write(&path, r#"{"inspector_w": 9999.0}"#).unwrap();
        assert_eq!(load(&path).inspector_w, INSPECTOR_MAX_W);
        std::fs::write(&path, r#"{"inspector_w": 10.0}"#).unwrap();
        assert_eq!(load(&path).inspector_w, INSPECTOR_MIN_W);
        std::fs::write(&path, "{}").unwrap();
        let loaded = load(&path);
        assert!(loaded.inspector_open);
        assert_eq!(loaded.inspector_w, INSPECTOR_DEFAULT_W);
    }

    /// r.md #75: 壊れた / 手書きの `app_config.json` で 5 秒や 9999 秒が来ても、
    /// VOICEVOX engine を落とさない (= load 時に必ず有効範囲へ畳む)。
    #[test]
    fn load_clamps_chunk_secs_out_of_range() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("app_config.json");
        std::fs::write(&path, r#"{"voicevox_chunk_secs": 9999.0}"#).unwrap();
        assert_eq!(
            load(&path).voicevox_chunk_secs,
            common::voicevox_phrase::MAX_CHUNK_SECS
        );
        std::fs::write(&path, r#"{"voicevox_chunk_secs": 5.0}"#).unwrap();
        assert_eq!(
            load(&path).voicevox_chunk_secs,
            common::voicevox_phrase::MIN_CHUNK_SECS
        );
        // 未指定は既定 (60 秒)。
        std::fs::write(&path, "{}").unwrap();
        assert_eq!(
            load(&path).voicevox_chunk_secs,
            common::voicevox_phrase::DEFAULT_CHUNK_SECS
        );
    }

    #[test]
    fn load_returns_default_when_missing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nope.json");
        assert!(load(&path).resource_monitor_enabled); // default = true
    }

    #[test]
    fn load_tolerates_unknown_and_missing_fields() {
        // 将来フィールドが増えても古い JSON が読め、 欠落は default で埋まる。
        let dir = tempdir().unwrap();
        let path = dir.path().join("partial.json");
        std::fs::write(&path, "{}").unwrap();
        let loaded = load(&path);
        assert!(loaded.resource_monitor_enabled); // 欠落 → default true
        // r.md #48: theme が無い旧 config でも既定テーマで起動できる。
        assert_eq!(loaded.theme, crate::theme::DEFAULT_THEME_ID);
        assert!(!loaded.settings_open);
    }
}
