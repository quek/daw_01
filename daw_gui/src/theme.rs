//! daw_gui の theme — ui-core 汎用パレット + DAW 固有トークンの合成、およびテーマの読み込み。
//!
//! 汎用 UI トークン (chrome / meter / waveform / curve / selection / grid) は
//! [`daw_ui_core::theme::Palette`] が SSoT。DAW 固有の意味色 (playhead / record / solo /
//! clip / ghost) と、ui-core が持たないアプリ固有クローム (プラグインタグ / 鍵盤 /
//! ヘルプのキー表記 / 映像プレビュー) だけを **アプリ層のここ** で定義する
//! (arch 不変条件 #8: daw-ui core は DAW ドメインを持たない)。
//!
//! ## 所有者 (r.md #48)
//!
//! - [`Theme`] が「いま有効なテーマ」。`AppData.theme` が SSoT。
//! - `Theme.core` は `Arc<Palette>` で、**`UiHost` が持つ実体と同じもの**を指す
//!   (runner が毎フレーム `UiHost::set_palette(theme.core.clone())` を呼ぶ)。複製しない。
//! - call site は `app.theme.core.<token>` (汎用) / `app.theme.daw.<token>` (DAW 固有) で読む。
//!   `ui` が手元にあるなら `ui.palette()` でも同じ実体が取れる (ui-core widget 用)。
//!
//! ## テーマは後から追加できる
//!
//! `~/.local/share/daw_01/themes/*.json` に置いたファイルが設定画面の一覧に出る。
//! 形式は「ベース + 差分」:
//!
//! ```json
//! { "name": "Solarized Dark", "base": "dark", "colors": { "accent": "#268bd2" } }
//! ```
//!
//! 書かなかったトークンは `base` から継承するので、**後からトークンが増えても既存の
//! テーマファイルは壊れない**。ほかの色から分かれたトークンは、元の色だけを書いたファイルでは元の色に従う
//! ([`FOLLOWS`])。未知のキーは警告して無視する (前方互換)。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use daw_ui_core::palette;
use daw_ui_renderer::Color;
use serde::Deserialize;

pub use daw_ui_core::theme::{Palette, WaveformInk, contrast_ratio, srgb, srgba, srgb_to_linear};

palette! {
    /// daw_gui 固有の色トークン。DAW の意味色 (playhead / record / solo / clip) と、
    /// ui-core が持たないアプリ固有クローム (プラグインタグ / 鍵盤 / ヘルプ / 映像プレビュー)。
    ///
    /// 彩度を持つのはここと ui-core の meter / waveform ramp だけで、chrome は寒色基調に統一。
    ///
    /// ダーク値は **linear 直値** (歴史的にこの空間で調整済み)、ライト値は [`srgb`] で
    /// **画面上の見た目**から書く ([`Palette`] と同じ規約)。ライトは色相を保ったまま明度を
    /// 落として彩度を上げ、明るい床の上でも同じ意味に読めるようにしてある。
    pub struct DawColors {
        // ===== 機能 (semantic) 状態色 =====

        /// 再生ヘッド線 (arrangement / piano-roll / audio editor)。寒色フィールドで唯一「叫ぶ」warm coral。
        playhead: Color::rgb(1.00, 0.34, 0.20), srgb(0.839, 0.271, 0.094);
        /// record-arm / MIDI record / mute ON。予約された alarm red。
        record: Color::rgb(0.90, 0.26, 0.30), srgb(0.757, 0.102, 0.133);
        /// record-mode arm (録音モード待機) の orange。
        record_arm: Color::rgb(0.90, 0.50, 0.22), srgb(0.753, 0.353, 0.055);
        /// solo ON / metronome ON。予約された warning yellow。
        solo: Color::rgb(0.97, 0.82, 0.30), srgb(0.910, 0.725, 0.039);
        /// play / transport 稼働 LED。わずかに teal 寄りの green。
        play: Color::rgb(0.28, 0.80, 0.48), srgb(0.071, 0.502, 0.251);

        // ===== clip 既定色 / ドラッグゴースト =====

        /// track 未着色時の clip 既定塗り。
        clip_default: Color::rgb(0.22, 0.34, 0.52), srgb(0.361, 0.486, 0.659);
        /// clip 既定枠。
        clip_default_border: Color::rgb(0.30, 0.46, 0.66), srgb(0.243, 0.353, 0.502);
        /// ドラッグ複製ゴースト: リンク (元と連動) = green。
        ghost_linked: Color::rgb(0.42, 0.86, 0.58), srgb(0.094, 0.604, 0.306);
        /// ドラッグ複製ゴースト: 独立 (新規実体) = orange。
        ghost_independent: Color::rgb(1.00, 0.70, 0.34), srgb(0.784, 0.459, 0.063);

        // ===== プラグイン分類タグ (plugin picker) =====

        /// フォーマット表記 (CLAP / VST3)。
        tag_format: Color::rgb(0.55, 0.78, 0.95), srgb(0.086, 0.408, 0.722);
        /// 楽器プラグイン。
        tag_instrument: Color::rgb(0.58, 0.85, 0.55), srgb(0.118, 0.518, 0.220);
        /// エフェクトプラグイン。
        tag_fx: Color::rgb(0.55, 0.78, 0.95), srgb(0.086, 0.408, 0.722);
        /// MIDI プラグイン。
        tag_midi: Color::rgb(0.95, 0.74, 0.45), srgb(0.690, 0.416, 0.047);
        /// 映像エフェクト。
        tag_video: Color::rgb(0.80, 0.62, 0.95), srgb(0.478, 0.220, 0.690);

        // ===== automation / modulation =====

        /// automation lane ヘッダの薄い藤色 (inspector の automate トグル ON と共有)。
        automation_lane: Color::rgb(0.78, 0.55, 0.85), srgb(0.478, 0.235, 0.612);
        /// カーブエディタのノード hover (淡黄)。
        node_hover: Color::rgb(1.00, 1.00, 0.60), srgb(0.604, 0.518, 0.063);
        /// カーブエディタのノード drag (珊瑚)。
        node_drag: Color::rgb(0.95, 0.45, 0.40), srgb(0.753, 0.157, 0.118);

        // ===== 内蔵 FM シンセのオペレーター (OP1〜OP4) =====

        fm_op1: Color::rgb(0.32, 0.62, 1.00), srgb(0.106, 0.388, 0.804);
        fm_op2: Color::rgb(1.00, 0.55, 0.20), srgb(0.741, 0.341, 0.024);
        fm_op3: Color::rgb(0.32, 0.80, 0.42), srgb(0.082, 0.494, 0.239);
        fm_op4: Color::rgb(0.76, 0.52, 1.00), srgb(0.494, 0.243, 0.780);
        /// そのフィルター。
        fm_filter: Color::rgb(0.95, 0.45, 0.62), srgb(0.733, 0.153, 0.361);

        // ===== ミキサー =====

        /// 内蔵チャンネルストリップの EQ カーブ線 (docs/plan_channel_strip.md §3)。
        /// automation (藤) / fx タグ (青) と衝突しない teal に置く。
        strip_eq_curve: Color::rgb(0.40, 0.85, 0.80), srgb(0.043, 0.451, 0.420);
        /// 内蔵コンプの GR メーターの塗り。減衰量 = 「熱」なので暖色、ただし
        /// record (赤) / solo (黄) の予約色とは別の琥珀。
        strip_gr: Color::rgb(0.95, 0.62, 0.28), srgb(0.729, 0.388, 0.031);

        // ===== ピアノロール =====

        /// 白鍵 (物理ピアノ鍵盤のメタファ。色相はテーマ非依存)。
        /// ライトは鍵盤パネル (`panel_raised`) よりわずかに白く、区切り線と合わせて境界が
        /// 出る紙白。実物のピアノをライト UI に置いたときの見えかたに合わせている。
        key_white: Color::rgb(0.92, 0.93, 0.95), srgb(0.992, 0.996, 1.000);
        /// 黒鍵。
        key_black: Color::rgb(0.10, 0.11, 0.13), srgb(0.180, 0.196, 0.220);
        /// velocity ランプの下端 (velocity 0)。
        note_velocity_low: Color::rgb(0.35, 0.55, 0.85), srgb(0.451, 0.588, 0.769);
        /// velocity ランプの上端 (velocity 127)。**ライトでは強いノートほど暗くなる**
        /// (明るい note-grid の上では「濃い = 強い」 が自然な読み方)。
        note_velocity_high: Color::rgb(0.70, 0.85, 0.95), srgb(0.090, 0.255, 0.494);

        // ===== アレンジ =====

        /// スライス区切り線 (選択色の借用をやめた専用トークン)。
        slice_divider: Color::rgb(1.00, 0.72, 0.24), srgb(0.690, 0.416, 0.031);
        /// 共有グループ hover 強調のリング (identity-neutral な中立色)。ダーク値は旧実装が
        /// 借用していた `TEXT` と厳密に一致させてある (ダークのピクセルを変えないため)。
        /// ライトでは暗中立色に反転するので、明るいクリップの上でも枠が沈まない。
        highlight_ring: Color::rgb(0.880, 0.902, 0.945), srgb(0.102, 0.122, 0.157);

        // ===== ヘルプ (F1) =====

        /// キーボードのキー表記 (ティール)。
        text_keycap: Color::rgb(0.52, 0.86, 0.78), srgb(0.055, 0.420, 0.361);
        /// マウスのジェスチャ表記 (アンバー、キーボードと一目で区別)。
        text_gesture: Color::rgb(0.93, 0.78, 0.46), srgb(0.588, 0.400, 0.039);

        // ===== 映像プレビュー (極性固定: 常に暗いキャンバスの上) =====
        // 映像の外側は**両テーマとも暗いまま**。書き出し動画の黒背景と対であり、
        // `--smoke-test` の判定 (backdrop の RGB sum ≈ 44 / near-black 閾値) の前提でもある。

        /// プレビューのレターボックス背景。
        video_canvas_bg: Color::rgb(0.05, 0.05, 0.07), Color::rgb(0.05, 0.05, 0.07);
        /// 映像未読込みのプレースホルダ文字。
        video_placeholder_text: Color::rgb(0.65, 0.70, 0.80), Color::rgb(0.65, 0.70, 0.80);
        /// グループ枠 (親グループの範囲表示)。
        video_group_outline: Color::rgba(0.45, 0.82, 1.00, 0.90), Color::rgba(0.45, 0.82, 1.00, 0.90);
        /// 選択枠。
        video_selection_stroke: Color::rgba(1.00, 0.95, 0.45, 0.85), Color::rgba(1.00, 0.95, 0.45, 0.85);
        /// 選択ハンドルの塗り。
        video_handle: Color::rgba(1.00, 0.95, 0.45, 1.00), Color::rgba(1.00, 0.95, 0.45, 1.00);
        /// 選択ハンドルの縁取り (映像の上で必ず立つ純黒)。
        video_handle_border: Color::rgba(0.00, 0.00, 0.00, 0.85), Color::rgba(0.00, 0.00, 0.00, 0.85);
    }
}

/// 操作 widget (button / dropdown / toggle / tab / text_input) の共通文字サイズ (px)。
/// transport の読み出し・トグル・Chain 見出し・mixer と同じ 12px。 runner が起動時に
/// `UiHost::set_control_font_size` へ渡し、 daw-ui の汎用 widget はこの値を既定にする
/// (r.md #103: dropdown 14 / button 16 が周囲の 11〜12px から跳ねて見えた)。
/// 意図的に大きくする所 (transport のアイコンボタン 16px 等) は style / `*_sized` で
/// 個別に上書きする。
pub const CONTROL_FONT_PX: f32 = 12.0;

/// 組込みテーマの id と表示名 (設定画面の並び順もこの順)。
pub const BUILTIN_THEMES: &[(&str, &str)] =
    &[("dark", "ダーク"), ("light", "ライト"), ("black", "ブラック"), ("pastel", "パステル")];

/// 既定テーマ id (初回起動 / 保存された id が見つからないときのフォールバック)。
pub const DEFAULT_THEME_ID: &str = "dark";

/// テーマの出どころ。設定画面が「組込み / ユーザーファイル」を出し分けるのに使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeSource {
    /// アプリに組み込まれたテーマ。
    Builtin,
    /// `themes/` ディレクトリの JSON。
    User(PathBuf),
}

/// いま有効なテーマ (汎用パレット + DAW 固有トークン)。
#[derive(Debug, Clone)]
pub struct Theme {
    /// 安定 id。組込みは [`BUILTIN_THEMES`] の id、ユーザーテーマはファイル名 (拡張子なし)。
    /// `app_config.json` に保存されるのはこれ。
    pub id: String,
    /// 設定画面に出す表示名。
    pub name: String,
    /// 出どころ。
    pub source: ThemeSource,
    /// 汎用 UI トークン。`UiHost` が持つ実体と同じ `Arc` を共有する (複製しない)。
    pub core: Arc<Palette>,
    /// DAW 固有トークン。
    pub daw: DawColors,
}

impl Default for Theme {
    fn default() -> Self {
        Self::builtin(DEFAULT_THEME_ID).expect("既定テーマは常に存在する")
    }
}

impl DawColors {
    /// 内蔵 FM シンセのエンベロープ `env` (`common::fm4::env_param`: OP1〜OP4、フィルター) の色。
    #[must_use]
    pub fn fm_env(&self, env: usize) -> Color {
        [self.fm_op1, self.fm_op2, self.fm_op3, self.fm_op4, self.fm_filter][env]
    }
}

impl Theme {
    /// 組込みテーマ。未知の id は `None`。
    #[must_use]
    pub fn builtin(id: &str) -> Option<Self> {
        let (core, daw) = match id {
            "dark" => (Palette::dark(), DawColors::dark()),
            "light" => (Palette::light(), DawColors::light()),
            "black" => black_colors(),
            "pastel" => pastel_colors(),
            _ => return None,
        };
        let name = BUILTIN_THEMES
            .iter()
            .find(|(bid, _)| *bid == id)
            .map(|(_, n)| (*n).to_string())
            .unwrap_or_else(|| id.to_string());
        Some(Self { id: id.to_string(), name, source: ThemeSource::Builtin, core: Arc::new(core), daw })
    }
}

/// 組込み「ブラック」: ダークを土台に、面を純黒寄りの無彩色へ、アクセントを緑へ差し替える
/// (ダークの寒色スレートから青みを抜く)。書かなかったトークン (meter / waveform / 意味色 / 極性固定インク) は
/// ダークのまま。値は [`srgb`] で画面上の見た目から書く。
fn black_colors() -> (Palette, DawColors) {
    let mut c = Palette::dark();
    // 面 (elevation): 床が真っ黒、panel / control の順に持ち上げる。
    c.window_bg = srgb(0.000, 0.000, 0.000);
    c.inset_bg = srgb(0.020, 0.020, 0.020);
    c.inset_bg_hover = srgb(0.070, 0.070, 0.070);
    c.header = srgb(0.039, 0.039, 0.039);
    c.panel = srgb(0.055, 0.055, 0.055);
    c.panel_raised = srgb(0.082, 0.082, 0.082);
    c.control = srgb(0.110, 0.110, 0.110);
    c.control_hover = srgb(0.157, 0.157, 0.157);
    c.control_active = srgb(0.200, 0.200, 0.200);
    c.border = srgb(0.165, 0.165, 0.165);
    c.border_hover = srgb(0.255, 0.255, 0.255);
    c.text = srgb(0.910, 0.910, 0.910);
    c.text_dim = srgb(0.620, 0.620, 0.620);
    c.text_faint = srgb(0.420, 0.420, 0.420);
    // アクセント: 緑。上に載る文字は `ink_on_accent` (= 暗インク) が自動で選ぶ。
    c.accent = srgb(0.180, 0.800, 0.400);
    c.scope_right = c.accent;
    c.accent_wash = srgba(0.180, 0.800, 0.400, 0.20);
    // 明るい緑の塗り (選択行 / menu hover) の上の文字。ダークの暗インク (濃いグレー) では緑の上で沈むので純黒。
    c.ink_on_bright = srgb(0.0, 0.0, 0.0);
    c.border_focus = srgb(0.180, 0.800, 0.400);
    c.focus_ring = srgb(0.450, 0.900, 0.600);
    c.marquee_fill = srgba(0.180, 0.800, 0.400, 0.18);
    c.marquee_border = srgba(0.300, 0.880, 0.500, 0.85);
    c.scrub_drag_bg = srgb(0.090, 0.290, 0.160);
    // 無彩色のグリッド / スクロールバー / つまみ / 暗転。
    c.grid_line = srgba(1.0, 1.0, 1.0, 0.08);
    c.grid_line_strong = srgba(1.0, 1.0, 1.0, 0.18);
    c.grid_line_faint = srgba(1.0, 1.0, 1.0, 0.045);
    c.scrollbar_track = srgba(1.0, 1.0, 1.0, 0.04);
    c.scrollbar_thumb = srgba(1.0, 1.0, 1.0, 0.40);
    c.scrollbar_thumb_hover = srgba(1.0, 1.0, 1.0, 0.65);
    c.handle = srgb(0.850, 0.850, 0.850);
    c.handle_active = srgb(1.000, 1.000, 1.000);
    c.backdrop = srgba(0.0, 0.0, 0.0, 0.70);
    // 行を沈める overlay は純黒に (ダークの値は床より明るい寒色チントで、黒い床の上では逆に行を明るくする)。
    c.row_dim_ink = srgba(0.0, 0.0, 0.0, 0.40);

    let mut d = DawColors::dark();
    // 未着色クリップの既定も緑系 (アクセントと揃える)。
    d.clip_default = srgb(0.110, 0.380, 0.200);
    d.clip_default_border = srgb(0.180, 0.560, 0.310);
    d.highlight_ring = srgb(0.910, 0.910, 0.910);
    (c, d)
}

/// 組込み「パステル」: ライトを土台に、床をラベンダー、バーとパネルを淡い桜色、窪みを水色寄りの藤色、accent・
/// 計測・カーブを桜色へ差し替える。accent は淡いので、線と文字の元になる
/// `border_focus` は同系で濃いローズにする。値は [`srgb`] で画面上の見た目から書く。
fn pastel_colors() -> (Palette, DawColors) {
    let mut c = Palette::light();
    // 文字・塗りの上の文字・暗転・枠に共通の濃いプラムと、グリッドの紫。
    let plum = srgb(0.216, 0.165, 0.310);
    let grid = srgb(0.302, 0.180, 0.502);
    // 面: 床 (ラベンダー) の上に、淡い桜色の panel → raised が浮く。白は使わない。
    c.window_bg = srgb(0.886, 0.863, 0.949);
    c.inset_bg = srgb(0.835, 0.847, 0.953);
    c.inset_bg_hover = srgb(0.871, 0.878, 0.969);
    c.panel = srgb(0.988, 0.914, 0.937);
    // バー・トラックの見出しはインスペクタなどのパネルと同じ面にする。
    c.header = c.panel;
    c.panel_raised = srgb(0.996, 0.941, 0.953);
    c.control = srgb(0.922, 0.890, 0.976);
    c.control_hover = srgb(0.867, 0.824, 0.957);
    c.control_active = srgb(0.804, 0.761, 0.937);
    c.border = srgb(0.722, 0.659, 0.827);
    c.border_hover = srgb(0.600, 0.510, 0.745);
    c.border_focus = srgb(0.804, 0.369, 0.533);
    // 文字: 黒でなく濃いプラム。
    c.text = plum;
    c.text_dim = srgb(0.392, 0.337, 0.494);
    c.text_faint = srgb(0.565, 0.518, 0.659);
    c.text_error = srgb(0.725, 0.118, 0.255);
    // アクセント: 桜色。上に載る文字は `ink_on_accent` (= 暗インク) が自動で選ぶ。
    c.accent = srgb(0.980, 0.690, 0.792);
    c.accent_wash = srgba(0.965, 0.545, 0.690, 0.28);
    // 桜色や淡いクリップの上の文字も、本文と同じ濃いプラム。
    c.ink_on_bright = plum;
    c.selection_warm = srgb(1.000, 0.718, 0.475);
    c.loop_band = srgb(0.290, 0.545, 0.780);
    c.marquee_fill = srgba(0.910, 0.451, 0.635, 0.18);
    c.marquee_border = srgba(0.780, 0.290, 0.490, 0.85);
    c.focus_ring = srgb(0.780, 0.349, 0.557);
    // 標識の裏打ちチップ (ランチャーの ■ / ▶) も灰色でなくプラムに。
    c.scrim = plum.with_alpha(0.50);
    // グリッド / スクロールバー / つまみ / 暗転: ライトの寒色インクを紫へ。
    c.grid_line = grid.with_alpha(0.13);
    c.grid_line_strong = grid.with_alpha(0.28);
    c.grid_line_faint = grid.with_alpha(0.07);
    c.scrollbar_track = grid.with_alpha(0.07);
    c.scrollbar_thumb = srgba(0.478, 0.376, 0.678, 0.50);
    c.scrollbar_thumb_hover = srgba(0.400, 0.290, 0.620, 0.70);
    c.handle = srgb(0.439, 0.353, 0.616);
    // ノブの指針もこの色なので、黒に見えない明るめのすみれ色にする。
    c.handle_active = srgb(0.518, 0.376, 0.784);
    c.backdrop = plum.with_alpha(0.38);
    c.scrub_drag_bg = srgb(0.769, 0.835, 0.976);
    c.scrub_drag_bg_warm = srgb(1.000, 0.851, 0.765);
    c.ime_preedit_underline = srgb(0.729, 0.384, 0.196);
    // 状態色 (DSP / CPU の文字): 「正常」 は緑でなくすみれ色。桜色だと超過の赤と紛れる。
    c.meter_green = srgb(0.478, 0.337, 0.757);
    c.meter_yellow = srgb(0.651, 0.494, 0.086);
    c.meter_red = srgb(0.800, 0.216, 0.337);
    // レベルメーターの棒: 桜色 → ローズ → 珊瑚 (0 dB 超えの赤だけは警告として残す)。
    c.level_low = srgb(0.980, 0.620, 0.745);
    c.level_mid = srgb(0.945, 0.455, 0.620);
    c.level_high = srgb(0.945, 0.420, 0.380);
    c.scope_right = c.meter_green;
    // LFO / MSEG の線も棒メーターと同じ桜色。
    c.curve = c.level_low;

    let mut d = DawColors::light();
    d.playhead = srgb(0.910, 0.290, 0.376);
    d.record = srgb(0.831, 0.216, 0.345);
    d.record_arm = srgb(0.835, 0.435, 0.227);
    d.solo = srgb(0.984, 0.816, 0.400);
    // 再生中もほかの ON と同じ桜色。
    d.play = c.accent;
    // 未着色クリップの既定はミント。枠は半透明のプラムを塗りに重ね、クリップの色を濃くした色にする。
    d.clip_default = srgb(0.690, 0.886, 0.824);
    d.clip_default_border = plum.with_alpha(0.40);
    // リンク複製のゴーストは桜色 (独立の橙とは色相で分かれる)、EQ カーブは 1px の細線なので一段濃いローズ。
    d.ghost_linked = srgb(0.945, 0.455, 0.690);
    d.strip_eq_curve = c.level_mid;
    d.automation_lane = srgb(0.569, 0.322, 0.698);
    // 鍵盤とノート: 黒鍵は濃いプラム、ノートは桜色 (弱) → 濃いすみれ (強)。
    d.key_white = srgb(1.000, 0.992, 0.996);
    d.key_black = srgb(0.286, 0.231, 0.388);
    d.note_velocity_low = srgb(0.937, 0.682, 0.800);
    d.note_velocity_high = srgb(0.420, 0.267, 0.690);
    d.highlight_ring = plum;
    (c, d)
}

/// テーマファイルの中身。全フィールド省略可 (= ダークをそのまま使う)。
#[derive(Debug, Deserialize)]
struct ThemeFile {
    /// 表示名。省略時はファイル名 (拡張子なし)。
    #[serde(default)]
    name: Option<String>,
    /// 継承元の**組込み** id。省略時は `"dark"`。
    #[serde(default)]
    base: Option<String>,
    /// トークン名 → 色 (`#rgb` / `#rrggbb` / `#rrggbbaa`)。core と daw を混ぜて書ける。
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

/// `#rgb` / `#rrggbb` / `#rrggbbaa` を [`Color`] に。先頭の `#` は省略可。
///
/// **hex は「画面上でその色に見える」 sRGB 値**として解釈し、[`srgb_to_linear`] で
/// パレットの保持空間 (linear) へ変換する。render target が `Rgba8UnormSrgb` で GPU が
/// 表示時に sRGB エンコードするため、変換せずに入れるとテーマ作者の意図よりずっと明るい
/// 色になる (カラーピッカーで拾った `#268bd2` が水色になる)。alpha はブレンド係数なので
/// 変換しない。
fn parse_hex_color(s: &str) -> Option<Color> {
    let h = s.trim().strip_prefix('#').unwrap_or(s.trim());
    // 以降は byte index でスライスするので、**ASCII でなければここで弾く**。
    // 多バイト文字 (例 "ああ" = 6 byte) は長さ判定を通り抜けて UTF-8 境界を割り、
    // スライスが panic する (= ユーザーのテーマファイル 1 行でアプリが落ちる)。
    if !h.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| f32::from(v) / 255.0);
    let nibble = |i: usize| {
        u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| f32::from(v * 17) / 255.0)
    };
    match h.len() {
        3 => Some(srgb(nibble(0)?, nibble(1)?, nibble(2)?)),
        4 => Some(srgba(nibble(0)?, nibble(1)?, nibble(2)?, nibble(3)?)),
        6 => Some(srgb(byte(0)?, byte(2)?, byte(4)?)),
        8 => Some(srgba(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        _ => None,
    }
}

/// (元の色, それに従う色)。ほかの色から分かれたトークンの一覧。テーマファイルが元の色だけを書いていれば、
/// 従う側も同じ色にする (分かれる前に書かれたファイルの見た目を変えない)。`meter_orange` は `level_high` の旧名。
const FOLLOWS: &[(&str, &str)] = &[
    ("accent", "border_focus"),
    ("accent", "scope_right"),
    ("meter_green", "level_low"),
    ("meter_yellow", "level_mid"),
    ("meter_orange", "level_high"),
];

/// テーマ JSON 1 本を [`Theme`] に。パース失敗は `Err`、**未知のトークン名は警告して無視**
/// (前方/後方互換: 新トークンが増えても古いテーマファイルが壊れず、古い daw_01 で
/// 新しいテーマファイルを開いても落ちない)。
///
/// # Errors
/// ファイルが読めない / JSON として壊れている / `base` が未知の組込み id のとき。
pub fn load_theme_file(path: &Path) -> anyhow::Result<Theme> {
    let text = std::fs::read_to_string(path)?;
    let file: ThemeFile = serde_json::from_str(&text)?;
    let base_id = file.base.as_deref().unwrap_or(DEFAULT_THEME_ID);
    let base = Theme::builtin(base_id).ok_or_else(|| {
        let ids: Vec<&str> = BUILTIN_THEMES.iter().map(|(id, _)| *id).collect();
        anyhow::anyhow!("未知のベーステーマ \"{base_id}\" (使えるのは {})", ids.join(" / "))
    })?;

    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("テーマファイル名を id にできない: {}", path.display()))?;

    let mut core = (*base.core).clone();
    let mut daw = base.daw;
    for (key, value) in &file.colors {
        let Some(color) = parse_hex_color(value) else {
            tracing::warn!(theme = %id, key, value, "色として読めない値 (#rgb / #rrggbb / #rrggbbaa)");
            continue;
        };
        let follower = FOLLOWS.iter().any(|(source, _)| *source == key.as_str());
        for (_, dependent) in FOLLOWS.iter().filter(|(source, dep)| *source == key.as_str() && !file.colors.contains_key(*dep)) {
            core.set_by_name(dependent, color);
        }
        if !core.set_by_name(key, color) && !daw.set_by_name(key, color) && !follower {
            tracing::warn!(theme = %id, key, "未知のトークン名 (無視)");
        }
    }

    Ok(Theme {
        name: file.name.unwrap_or_else(|| id.clone()),
        id,
        source: ThemeSource::User(path.to_path_buf()),
        core: Arc::new(core),
        daw,
    })
}

/// 選べるテーマ全部 (組込み → ユーザー、それぞれ宣言順 / 名前順)。
///
/// `themes_dir` が無い / 読めない場合は組込みのみ。ユーザーテーマの id が組込みと衝突したら
/// `file:<id>` に退避して両方出す (ユーザーが `dark.json` を置いても組込みが消えない)。
#[must_use]
pub fn available_themes(themes_dir: Option<&Path>) -> Vec<Theme> {
    let mut out: Vec<Theme> =
        BUILTIN_THEMES.iter().filter_map(|(id, _)| Theme::builtin(id)).collect();

    let Some(dir) = themes_dir else { return out };
    let Ok(entries) = std::fs::read_dir(dir) else { return out };

    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")))
        .collect();
    paths.sort();

    for path in paths {
        match load_theme_file(&path) {
            Ok(mut theme) => {
                if out.iter().any(|t| t.id == theme.id) {
                    theme.id = format!("file:{}", theme.id);
                }
                out.push(theme);
            }
            Err(e) => tracing::warn!(path = %path.display(), error = ?e, "テーマファイルを読めない"),
        }
    }
    out
}

/// id からテーマを解決する。見つからなければ既定テーマ。
/// 保存された id のテーマファイルが消えていても起動できるようにするための SSoT。
#[must_use]
pub fn resolve(themes_dir: Option<&Path>, id: &str) -> Theme {
    available_themes(themes_dir)
        .into_iter()
        .find(|t| t.id == id)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_parsing_covers_every_accepted_form() {
        let cases = [
            ("#000", srgb(0.0, 0.0, 0.0)),
            ("fff", srgb(1.0, 1.0, 1.0)),
            ("#ff8000", srgb(1.0, 128.0 / 255.0, 0.0)),
            ("#ff800080", srgba(1.0, 128.0 / 255.0, 0.0, 128.0 / 255.0)),
            ("#0f08", srgba(0.0, 1.0, 0.0, 136.0 / 255.0)),
        ];
        for (text, expected) in cases {
            assert_eq!(parse_hex_color(text), Some(expected), "input={text}");
        }
        for bad in ["", "#12345", "zzzzzz", "#12"] {
            assert_eq!(parse_hex_color(bad), None, "input={bad}");
        }
        // 多バイト文字は **byte 長で判定を通り抜けて UTF-8 境界を割る**ので、
        // ASCII ガードが無いとスライスで panic する (ユーザーのテーマファイル 1 行で落ちる)。
        for bad in ["ああ", "#ああああ", "＃ffffff", "ff００ff"] {
            assert_eq!(parse_hex_color(bad), None, "input={bad}");
        }
    }

    /// テーマ作者が書く hex は **画面色**。パレットは linear で持つので、
    /// 変換されずに入ると「カラーピッカーで拾った色より明るい」 テーマになる。
    /// alpha はブレンド係数なので素通し。
    #[test]
    fn hex_is_interpreted_as_screen_srgb_and_stored_as_linear() {
        let c = parse_hex_color("#808080").unwrap();
        let expected = srgb_to_linear(128.0 / 255.0);
        assert!((c.r - expected).abs() < 1e-6, "mid gray は linear へ: {c:?}");
        assert!(c.r < 0.5, "linear 値は sRGB 値より暗い: {}", c.r);
        // 両端は不動点。
        assert!((parse_hex_color("#000").unwrap().r - 0.0).abs() < 1e-6);
        assert!((parse_hex_color("#fff").unwrap().r - 1.0).abs() < 1e-6);
        assert!((parse_hex_color("#ffffff80").unwrap().a - 128.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn builtin_ids_resolve_and_unknown_does_not() {
        assert_eq!(Theme::builtin("dark").map(|t| t.id), Some("dark".to_string()));
        assert_eq!(Theme::builtin("light").map(|t| t.id), Some("light".to_string()));
        assert!(Theme::builtin("nope").is_none());
        assert!(Theme::builtin("dark").unwrap().core.is_dark());
        assert!(!Theme::builtin("light").unwrap().core.is_dark());
        assert!(Theme::builtin("black").unwrap().core.is_dark());
    }

    /// 淡い面の上でも文字が沈まない (強調の文字は、使う側と同じ `accent_text_on` を通して測る)。
    #[test]
    fn pastel_text_is_readable_on_every_chrome_surface() {
        let t = Theme::builtin("pastel").unwrap();
        let p = &t.core;
        assert!(!p.is_dark());
        for name in ["window_bg", "inset_bg", "header", "panel", "panel_raised", "control", "control_hover"] {
            let bg = p.get_by_name(name).unwrap();
            let (body, dim) = (contrast_ratio(p.text, bg), contrast_ratio(p.text_dim, bg));
            assert!(body >= 7.0, "{name}: 本文 {body:.2}");
            assert!(dim >= 4.5, "{name}: 二次テキスト {dim:.2}");
        }
        for (what, fg, bg) in [
            ("強調の文字", p.accent_text_on(p.panel), p.panel),
            ("accent 塗りの上の文字", p.ink_on_accent(), p.accent),
            ("エラー文字", p.text_error, p.panel),
        ] {
            let r = contrast_ratio(fg, bg);
            assert!(r >= 4.5, "{what} {r:.2}");
        }
        for name in ["meter_green", "meter_yellow", "meter_red"] {
            let r = contrast_ratio(p.get_by_name(name).unwrap(), p.panel);
            assert!(r >= 3.0, "{name} {r:.2}");
        }
    }

    /// 「ベース + 差分」 の要: **書かなかった色はベースから継承する**。
    /// これが成り立つから、後からトークンを足しても既存のテーマファイルが壊れない。
    #[test]
    fn user_theme_inherits_unspecified_tokens_from_its_base() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("solarized.json");
        std::fs::write(
            &path,
            r##"{ "name": "Solarized", "base": "light",
                  "colors": { "accent": "#268bd2", "playhead": "#cb4b16", "nope": "#fff" } }"##,
        )
        .unwrap();

        let theme = load_theme_file(&path).unwrap();
        assert_eq!(theme.id, "solarized");
        assert_eq!(theme.name, "Solarized");
        assert_eq!(theme.source, ThemeSource::User(path.clone()));
        // 指定した core / daw トークンは上書きされる。
        assert_eq!(theme.core.accent, parse_hex_color("#268bd2").unwrap());
        assert_eq!(theme.daw.playhead, parse_hex_color("#cb4b16").unwrap());
        // 指定しなかったトークンは base (light) のまま = 継承。
        let light = Theme::builtin("light").unwrap();
        assert_eq!(theme.core.panel, light.core.panel);
        assert_eq!(theme.daw.solo, light.daw.solo);
        // 元の色から分かれたトークンは、元の色だけを書けば付いてくる。
        assert_eq!(theme.core.border_focus, theme.core.accent);
        assert_eq!(theme.core.scope_right, theme.core.accent);
        assert_eq!(theme.core.level_mid, light.core.level_mid, "元の色を書いていなければベースのまま");
        // 未知キーは無視されるだけで、読み込み自体は成功する (前方互換)。
    }

    /// 従う側を自分で書いたテーマでは、書いた色が勝つ。旧名も効く。
    #[test]
    fn explicit_colors_win_over_the_followed_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mine.json");
        std::fs::write(&path, r##"{ "colors": { "accent": "#268bd2", "border_focus": "#ff0000", "meter_orange": "#00ff00" } }"##).unwrap();
        let theme = load_theme_file(&path).unwrap();
        assert_eq!(theme.core.border_focus, parse_hex_color("#ff0000").unwrap());
        assert_eq!(theme.core.level_high, parse_hex_color("#00ff00").unwrap());
    }

    /// 従う関係の名前がトークンとずれたら、黙って効かなくなる。
    #[test]
    fn follows_names_existing_tokens() {
        for (_, dependent) in FOLLOWS {
            assert!(Palette::token_names().contains(dependent), "{dependent}");
        }
    }

    #[test]
    fn user_theme_with_colliding_id_does_not_hide_the_builtin() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("dark.json"), r#"{ "colors": {} }"#).unwrap();
        let themes = available_themes(Some(dir.path()));
        let ids: Vec<&str> = themes.iter().map(|t| t.id.as_str()).collect();
        assert!(ids.contains(&"dark"), "組込みが消えない: {ids:?}");
        assert!(ids.contains(&"file:dark"), "ユーザーテーマも出る: {ids:?}");
    }

    #[test]
    fn resolve_falls_back_to_the_default_theme_when_the_id_is_gone() {
        // 保存済み id のテーマファイルを消してもアプリが起動できること。
        assert_eq!(resolve(None, "deleted-theme").id, DEFAULT_THEME_ID);
        assert_eq!(resolve(None, "light").id, "light");
    }

    #[test]
    fn daw_token_set_by_name_covers_every_declared_token() {
        let mut d = DawColors::dark();
        for name in DawColors::token_names() {
            assert!(d.set_by_name(name, Color::WHITE), "未対応のトークン名: {name}");
        }
        assert!(!d.set_by_name("no_such_token", Color::WHITE));
    }

    #[test]
    fn video_canvas_stays_dark_in_every_builtin_theme() {
        // 映像の外側は書き出し動画の黒背景と対であり、`--smoke-test` の
        // near-black 判定の前提でもある。ライトで明色に倒してはいけない。
        for (id, _) in BUILTIN_THEMES {
            let t = Theme::builtin(id).unwrap();
            assert_eq!(t.daw.video_canvas_bg, DawColors::dark().video_canvas_bg, "theme={id}");
        }
    }
}
