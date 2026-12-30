//! CLAP plugin database.
//!
//! Scans system CLAP directories, enumerates every descriptor inside each
//! `.clap` file, and caches the resulting ID → (path, descriptor index) map
//! on disk so subsequent launches avoid the scan cost.
//!
//! Plugin state files save **plugin IDs**, not paths, so projects are
//! portable across machines as long as the same plugin (any path) is
//! installed.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::plugin_format::PluginFormat;
use crate::unreadable_plugin::UnreadablePlugin;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    /// Stable plugin identifier. For CLAP this is
    /// `clap_plugin_descriptor.id` (e.g. `com.vcvrack.rack`). For VST3 it
    /// is the class UUID rendered as 32 hex chars (no dashes).
    pub id: String,
    /// Which backend hosts this plugin. Defaults to CLAP so pre-VST3
    /// caches upgrade cleanly.
    #[serde(default)]
    pub format: PluginFormat,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vendor: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Absolute path to the plugin binary: a `.clap` file or, for VST3, the
    /// `.vst3` bundle directory (or a single-file module).
    pub path: PathBuf,
    /// Index within the factory. A single `.clap`/`.vst3` can host multiple
    /// descriptors (e.g. VCV Rack's `rack` / `rack.fx` / `rack.generator`,
    /// or a VST3 vendor shipping several classes in one module).
    pub descriptor_index: u32,
    /// ポート構成（capability の **Single Source of Truth**）。
    /// `note 入力`を持つ（= MIDI/note を受け取れる）。probe で確定。
    /// 旧 cache（フィールド無し）は `#[serde(default)]` で `false` に load される
    /// (= 起動時 [`PluginDatabase::needs_port_probe`] が rescan を促す)。
    #[serde(default)]
    pub has_note_input: bool,
    /// `note 出力`を持つ = **生成器になれる**（Scaler 2 のような dual-role 判定の基準）。
    #[serde(default)]
    pub has_note_output: bool,
    /// `audio 出力`を持つ。
    #[serde(default)]
    pub has_audio_output: bool,
    /// `audio 入力`を持つ = **audio を加工できる (= エフェクト)**。v23 単一チェーン:
    /// 役割の位置導出で「audio を生成する音源 (audio_in 無し)」と「audio を加工する
    /// エフェクト (audio_in 有り)」を区別する決め手。実 plugin は MIDI 制御付き
    /// audio エフェクトが note_in を持つため、note 系だけでは音源と区別できない。
    /// 旧 cache は `#[serde(default)]` で `false`、`PORT_PROBE_VERSION` bump で再 probe。
    #[serde(default)]
    pub has_audio_input: bool,
    /// 映像 (RGBA テクスチャ) 入力ポートを持つ。内蔵映像効果
    /// (`builtin.video.*`) のみ true。外部 CLAP/VST3 は probe で常に false。
    #[serde(default)]
    pub has_video_input: bool,
    /// 映像 (RGBA テクスチャ) 出力ポートを持つ。
    #[serde(default)]
    pub has_video_output: bool,
    /// 埋め込みエディタ窓を持つ。probe で確定し、**ここが SSoT**。
    ///
    /// load 経路 (`set_slot_plugin`) はこれを問い合わせない。VST3 で答えを得る唯一の
    /// 手段が `createView("editor")` = エディタ実体の生成で、instance ごとにやると
    /// 実測 **+130 MiB / +860 ms** かかるため (`PluginProbe::has_embedded_gui` の
    /// doc に一次データ)。builtin は全て false (設定はホストの native UI 側)。
    ///
    /// **旧 cache (このフィールドが無い) は `true` に load する。** 未 probe で
    /// 「GUI 無し」と決めつけると、GUI を持つ plugin の行ボタンが param パネルに
    /// 化けてエディタを開けなくなる。外した側の害が小さい向き (= 楽観) に倒す。
    /// `PORT_PROBE_VERSION` bump により次の起動で自動 rescan が正しい値を入れる。
    #[serde(default = "default_true")]
    pub has_embedded_gui: bool,
}

/// CLAP ARA companion-API の feature タグ (ARACLAP.h の
/// `CLAP_PLUGIN_FEATURE_ARA_SUPPORTED` / `_ARA_REQUIRED`)。CLAP は descriptor の
/// features にこれを載せる。VST3 には feature list の概念が無いので、scan が ARA
/// factory を検出したとき同タグを features へ正規化して push する。これにより
/// [`PluginEntry::is_ara`] が CLAP / VST3 を区別なく `features` から派生できる。
pub const CLAP_FEATURE_ARA_SUPPORTED: &str = "ara:supported";
pub const CLAP_FEATURE_ARA_REQUIRED: &str = "ara:required";

impl PluginEntry {
    /// ARA (Audio Random Access) 対応プラグインか。`features` を SSoT に派生する
    /// ので専用フィールド・cache 変更は不要。CLAP は descriptor features の公式
    /// タグ、VST3 は scan が ARA factory 検出時に同タグを push 済み。
    pub fn is_ara(&self) -> bool {
        self.features
            .iter()
            .any(|f| f == CLAP_FEATURE_ARA_SUPPORTED || f == CLAP_FEATURE_ARA_REQUIRED)
    }
}

/// v23: port 構成 probe スキーマの現行版。 `PluginEntry` に記録する
/// port bool (note in/out・audio out/**in**) の取得方法・意味づけを変えたら上げる。
/// cache の `port_probe_version` がこれ未満なら、 起動時に再 probe (rescan) する。
/// v23: `has_audio_input` を追加したので 1 → 2 (= 既存 cache を再 probe させる)。
/// `has_video_input`/`has_video_output` を追加し probe 行を 6 キー化したので
/// 2 → 3 (= 旧 4-キー probe 結果の cache を再 probe させ、外部 plugin の video=false を確定)。
/// (r.md #5 ARA2) scan に ARA 検出 (CLAP `ara:supported` feature / VST3 `ARA Main
/// Factory Class` ペアリング) を追加したので 3 → 4 (= 旧 cache を再スキャンさせ、
/// 既存プラグインに `ara:supported` を付与する。これが無いと `is_ara()` が false の
/// ままで `sync_ara_documents` が `SetupAraDocument` を送らず ARA が無音になる)。
/// 5 → 6: DB に載せるパスの形を変えたので、走査し直して載せ直す。
/// 6 → 7: 走査のパスを、symlink を解いた実体から「探索ルートの形のまま」にした
/// (`daw_plugin_host::plugin_paths` の `existing_unique`。nix の profile では実体のパスが世代ごとに変わる)。
/// 同時に、symlink の `.clap` を走査が飛ばしていたのを直したので、走査し直して両方を DB に反映する。
/// 7 → 8: 走査の読み方を直した。VST3 の controller が別のクラスのとき (JUCE など) に「エディタ無し」と、音声入力も持つ LV2 の
/// 楽器 (Surge XT など) を「エフェクト」と読んでいた。LV2 の UI が別のファイルに書いた必須の feature も読む。
pub const PORT_PROBE_VERSION: u32 = 8;

/// [`PluginEntry::has_embedded_gui`] の serde 既定 (= 未 probe は楽観的に「GUI あり」)。
fn default_true() -> bool {
    true
}

/// plugin の一覧 (cache / scan の結果) と、id で引く索引。
///
/// `find_by_id` は毎フレームの名前解決や同期のたびに呼ばれるので、id → 位置の索引を持つ。`entries` を書き換える
/// 口はこの型のメソッド ([`Self::new`] / [`Self::update_entry`] / [`Self::ensure_builtins`] / 読み込み) だけで、
/// どれも索引を保つ (field は private なので、書き換えたのに索引が古いという状態は作れない)。
/// JSON の形は [`PluginDatabaseRepr`] (field 名と既定値は従来どおり)。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(from = "PluginDatabaseRepr", into = "PluginDatabaseRepr")]
pub struct PluginDatabase {
    entries: Vec<PluginEntry>,
    /// UNIX timestamp (seconds) of the last successful scan. Used for
    /// "rescan if older than X" heuristics in the future.
    scanned_at: Option<u64>,
    /// `PluginEntry` の port 構成 (3 bool) を probe で埋めた版
    /// ([`PORT_PROBE_VERSION`])。 古い cache (フィールド無し) は 0 に load され、
    /// [`PluginDatabase::needs_port_probe`] が再 probe を促す。
    port_probe_version: u32,
    /// 探したときに読めなかったファイル。
    unreadable: Vec<UnreadablePlugin>,
    /// id → `entries` の位置。同じ id が複数あれば先頭 (前から探したときと同じ答え)。
    by_id: HashMap<String, usize>,
}

/// [`PluginDatabase`] の JSON (cache file / scan subprocess の stdout) の形。
#[derive(Serialize, Deserialize)]
struct PluginDatabaseRepr {
    entries: Vec<PluginEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scanned_at: Option<u64>,
    #[serde(default)]
    port_probe_version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unreadable: Vec<UnreadablePlugin>,
}

impl From<PluginDatabaseRepr> for PluginDatabase {
    fn from(repr: PluginDatabaseRepr) -> Self {
        Self::new(repr.entries, repr.scanned_at, repr.port_probe_version).with_unreadable(repr.unreadable)
    }
}

impl From<PluginDatabase> for PluginDatabaseRepr {
    fn from(db: PluginDatabase) -> Self {
        Self { entries: db.entries, scanned_at: db.scanned_at, port_probe_version: db.port_probe_version, unreadable: db.unreadable }
    }
}

impl PluginDatabase {
    /// `entries` から作る (`scanned_at` = 最後に scan した UNIX 秒、`port_probe_version` = port を probe した版)。
    #[must_use]
    pub fn new(entries: Vec<PluginEntry>, scanned_at: Option<u64>, port_probe_version: u32) -> Self {
        let mut db = Self { entries, scanned_at, port_probe_version, unreadable: Vec::new(), by_id: HashMap::new() };
        db.rebuild_index();
        db
    }

    /// 読めなかったファイルを添える。
    #[must_use]
    pub fn with_unreadable(mut self, unreadable: Vec<UnreadablePlugin>) -> Self {
        self.unreadable = unreadable;
        self
    }

    #[must_use]
    pub fn unreadable(&self) -> &[UnreadablePlugin] {
        &self.unreadable
    }

    /// 前の一覧 `old` から、読めなかったファイルのことを引き継ぐ: 今回は読まずに飛ばした `skipped` と、前は読めていたファイルの
    /// 中身。使えていたプラグインを、1 度読めなかっただけで無くさない (その時だけ遅かったのかもしれない)。
    pub fn inherit_unreadable(&mut self, old: &Self, skipped: &[PathBuf]) {
        for u in &mut self.unreadable {
            u.ids = match old.unreadable.iter().find(|o| o.path == u.path) {
                Some(o) => o.ids.clone(),
                None => old.entries.iter().filter(|e| e.path == u.path).map(|e| e.id.clone()).collect(),
            };
        }
        self.unreadable.extend(old.unreadable.iter().filter(|o| skipped.contains(&o.path)).cloned());
        let kept = old.entries.iter().filter(|e| self.is_unreadable(&e.path) && self.find_by_id(&e.id).is_none());
        // 古い版の調べた結果は、今の版の調べ (呼び側) が答えなければ残るので、調べていないときの値にしておく。
        let unprobed = old.port_probe_version < PORT_PROBE_VERSION;
        let kept: Vec<_> = kept.map(|e| PluginEntry { has_embedded_gui: e.has_embedded_gui || unprobed, ..e.clone() }).collect();
        self.entries.extend(kept);
        self.rebuild_index();
    }

    /// 最後に探したとき、`path` を読めなかったか。前に読めていれば、その中身は一覧に残っている。
    #[must_use]
    pub fn is_unreadable(&self, path: &Path) -> bool {
        self.unreadable.iter().any(|u| u.path == path)
    }

    /// 読めなかった `u` の中身が、前の走査から一覧に残っているか。
    #[must_use]
    pub fn still_lists(&self, u: &UnreadablePlugin) -> bool {
        self.entries.iter().any(|e| e.path == u.path)
    }

    /// 全 entry (builtin を注入済みなら builtin が先頭)。
    #[must_use]
    pub fn entries(&self) -> &[PluginEntry] {
        &self.entries
    }

    /// 最後に scan した UNIX 秒。
    #[must_use]
    pub fn scanned_at(&self) -> Option<u64> {
        self.scanned_at
    }

    /// port 構成を probe で埋めた版 ([`PORT_PROBE_VERSION`])。
    #[must_use]
    pub fn port_probe_version(&self) -> u32 {
        self.port_probe_version
    }

    /// port 構成を probe で埋めた版を記録する。
    pub fn set_port_probe_version(&mut self, version: u32) {
        self.port_probe_version = version;
    }

    /// `index` 番目の entry を書き換える (probe した port 構成の反映など)。id を変えたら索引を作り直す。
    /// 範囲外なら何もしない。
    pub fn update_entry(&mut self, index: usize, f: impl FnOnce(&mut PluginEntry)) {
        let Some(entry) = self.entries.get_mut(index) else { return };
        let id_before = entry.id.clone();
        f(entry);
        if entry.id != id_before {
            self.rebuild_index();
        }
    }

    /// Returns the entry with matching `id`, or `None` if absent (O(1)、同じ id が複数あれば先頭)。
    pub fn find_by_id(&self, id: &str) -> Option<&PluginEntry> {
        self.entries.get(*self.by_id.get(id)?)
    }

    fn rebuild_index(&mut self) {
        self.by_id.clear();
        for (i, e) in self.entries.iter().enumerate() {
            self.by_id.entry(e.id.clone()).or_insert(i);
        }
    }

    /// 起動時に port 構成の再 probe (= rescan) が要るか。 cache が旧版
    /// ([`PORT_PROBE_VERSION`] 未満) で、 かつ builtin 以外を 1 つ以上持つときと (LV2 は probe しないが、
    /// 走査が TTL から読み直す)、読めなかったファイルが入れ替わったとき。 builtin のみ / 空 DB では促さない。
    #[must_use]
    pub fn needs_port_probe(&self) -> bool {
        let has_external = !self.unreadable.is_empty() || self.entries.iter().any(|e| e.format != PluginFormat::Builtin);
        (self.port_probe_version < PORT_PROBE_VERSION && has_external) || self.unreadable.iter().any(|u| !u.is_unchanged())
    }

    /// daw_01-bundled builtin plugin (`PluginFormat::Builtin`) を entries
    /// 先頭に注入する。builtin はコードの [`builtin_descriptors`] が
    /// **Single Source of Truth** なので、cache load / scan のどちらを経由して
    /// メモリへ載せる場合も必ずこれで保証する。既存の builtin entry
    /// (古い cache 由来や重複) は format で除外してから注入するので冪等。
    ///
    /// これが無いと、builtin 追加前に保存された古い cache を load した
    /// セッションでは VOICEVOX 等が DB から欠落し、vocal track の instrument
    /// ロードが `find_by_id → None` で失敗する (= 自動合成が走らず歌わない)。
    pub fn ensure_builtins(&mut self) {
        self.entries.retain(|e| e.format != PluginFormat::Builtin);
        let mut merged = builtin_descriptors();
        merged.append(&mut self.entries);
        self.entries = merged;
        self.rebuild_index();
    }

    /// Load the cached database from disk. Missing file / invalid JSON
    /// returns `Ok(None)` rather than an error so callers can fall back
    /// to a fresh scan.
    ///
    /// The returned DB is **sanitised and ready to use**: entries with an
    /// empty `id` (corrupt cache) are dropped with a warning, and the
    /// builtin descriptors are re-injected via [`ensure_builtins`]. This
    /// makes "load 後は必ず builtin が居る" a function-level guarantee
    /// rather than an implicit convention each caller must remember.
    /// `ensure_builtins` is idempotent and `save_to_file` excludes builtins,
    /// so a save → load round-trip has no cumulative side effect on disk.
    ///
    /// [`ensure_builtins`]: PluginDatabase::ensure_builtins
    pub fn load_from_file(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let data = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut db: PluginDatabase = serde_json::from_str(&data)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        db.entries.retain(|e| {
            if e.id.is_empty() {
                tracing::warn!(
                    name = %e.name,
                    path = %e.path.display(),
                    "cache entry with empty id, dropping"
                );
                false
            } else {
                true
            }
        });
        // 畳まない版が書いた控え。
        db.entries = first_of_each_vst3_class(db.entries);
        // 索引は ensure_builtins が作り直す。
        db.ensure_builtins();
        Ok(Some(db))
    }

    /// Persist the database atomically (write to temp file + rename).
    ///
    /// builtin (`PluginFormat::Builtin`) はコードが **Single Source of Truth**
    /// なので **永続化しない**。ディスクには外部 plugin の scan 結果だけを書き、
    /// load 側は [`PluginDatabase::ensure_builtins`] で常にコードから builtin を
    /// 注入する。これで「古い cache に builtin が無い / 古い」乖離が構造的に
    /// 起きなくなる (= cache を消さずとも新 builtin が反映される)。除外は
    /// 永続化の 1 箇所に集約するので、ensure_builtins 後の DB を save しても
    /// 順序に関係なくディスクは外部 plugin のみになる。
    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let persisted = PluginDatabaseRepr {
            entries: self
                .entries
                .iter()
                .filter(|e| e.format != PluginFormat::Builtin)
                .cloned()
                .collect(),
            scanned_at: self.scanned_at,
            port_probe_version: self.port_probe_version,
            unreadable: self.unreadable.clone(),
        };
        let data = serde_json::to_string_pretty(&persisted)
            .context("failed to serialize plugin database")?;
        // 一時ファイル名は書き手ごとに別。以前の固定名 (`plugin_database.json.tmp`) は、
        // 同時に起動した 2 つの daw_gui が同じ一時ファイルへ交互に書き、混ざった JSON を公開し得た。
        crate::atomic_file::write_replace(path, data.as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))
    }
}

/// `daw_plugin_host --scan-plugins` に渡す環境変数。あれば標準の場所を見ず、`CLAP_PATH` / `VST3_PATH` / `LV2_PATH` に挙げた場所だけを
/// 走査する (検証用の起動が、ユーザーの入れたプラグインを読み込まないように)。
pub const SCAN_ONLY_ENV_PATHS: &str = "DAW01_SCAN_ONLY_ENV_PATHS";

/// Standard cache location: `~/.local/share/daw_01/plugin_database.json`
/// ([`crate::app_dirs::AppDirs::plugin_database`]).
pub fn default_cache_path() -> Option<PathBuf> {
    crate::app_dirs::AppDirs::production().map(|d| d.plugin_database())
}

/// Stable identifiers for daw_01-bundled (`PluginFormat::Builtin`) plugins.
/// These URIs are used as both the descriptor `id` and the `path` field
/// in the cached `PluginEntry`, mirroring how external plugins use a
/// real filesystem path. The plugin host's `builtin` module dispatches
/// on the URI to construct the Rust implementation.
pub const BUILTIN_ID_SILENCE: &str = "builtin://daw_01.silence";
pub const BUILTIN_ID_VOICEVOX: &str = "builtin://daw_01.voicevox";
/// 4 オペレーター FM シンセ (パラメーター表は [`crate::fm4`])。
pub const BUILTIN_ID_FM4: &str = "builtin://daw_01.fm4";
/// 物理モデルのピアノ (パラメーター表は [`crate::piano`])。
pub const BUILTIN_ID_PIANO: &str = "builtin://daw_01.piano";
/// r.md #110: プラグインピッカーに並ぶ「Parallel」 (並列 chain の container) の id。
/// plugin ではない (host に load しない、 `PluginDatabase` にも載らない) — picker が
/// この id を選んだら `Device::Parallel` を挿す。
pub const PARALLEL_PICKER_ID: &str = "builtin://daw_01.parallel";
/// r.md #129 / #134 / #135: picker に「内蔵」として並ぶ種類の id (`NativeKind::picker_id`)。plugin ではない
/// (host に load しない、`PluginDatabase` にも載らない) — picker がこの id を選んだら
/// `Device::Native` の追加分を挿す。
pub const NATIVE_COMP_PICKER_ID: &str = "builtin://daw_01.native.comp";
pub const NATIVE_EQ_PICKER_ID: &str = "builtin://daw_01.native.eq";
pub const NATIVE_BUS_COMP_PICKER_ID: &str = "builtin://daw_01.native.bus_comp";
pub const NATIVE_TONE_EQ_PICKER_ID: &str = "builtin://daw_01.native.tone_eq";
pub const NATIVE_REVERB_PICKER_ID: &str = "builtin://daw_01.native.reverb";
pub const NATIVE_DELAY_PICKER_ID: &str = "builtin://daw_01.native.delay";
pub const NATIVE_AUTO_FILTER_PICKER_ID: &str = "builtin://daw_01.native.auto_filter";
/// (talk) 字幕(テキスト表示)デバイス。`ClipContent::Text` clip を画面 overlay 化
/// するかの**表示ゲート marker** (`docs/plan_voicevox_talk.md` §1.2/§2)。shader 効果では
/// なく、`text_compose` が「このトラックに在るか」で表示を gate するだけ。`builtin.video.*`
/// 一族として video in/out port を立て、audio engine / plugin host から skip させる
/// (`PortConfig::is_video`)。`video_fx` の shader catalog には載せない (= FX executor が
/// `def_by_id` 未ヒットで素通り)。
pub const SUBTITLE_ID: &str = "builtin.video.subtitle";

/// 字幕デバイス ([`SUBTITLE_ID`] の builtin) か。映像 device だが Par を持たない (字幕の文字と書式は
/// daw_gui のインスペクタのクリップの帯で編集する、r.md #158)。「Par を開けるか / 開いた Par を覚えるか」の判定は
/// この 1 本を通す (汎用の param パネルを組まないのは、映像 device を先に弾く `PortConfig::is_video` が持つ)。
#[must_use]
pub fn is_subtitle(format: PluginFormat, plugin_id: &str) -> bool {
    format == PluginFormat::Builtin && plugin_id == SUBTITLE_ID
}

/// Returns the canonical list of daw_01-bundled plugin descriptors.
/// `scan_system` appends these unconditionally so the picker UI sees
/// them on every fresh scan. Order here is the order the picker
/// receives them.
pub fn builtin_descriptors() -> Vec<PluginEntry> {
    let version = env!("CARGO_PKG_VERSION");
    let instrument_features = vec![
        "instrument".to_string(),
        "synthesizer".to_string(),
    ];
    let mut entries = vec![
        PluginEntry {
            id: BUILTIN_ID_SILENCE.to_string(),
            format: PluginFormat::Builtin,
            name: "Silence (builtin)".to_string(),
            vendor: "daw_01".to_string(),
            version: version.to_string(),
            // Mirror CLAP feature taxonomy so pickers that filter by
            // category route this to the instrument list.
            features: instrument_features.clone(),
            path: PathBuf::from(BUILTIN_ID_SILENCE),
            descriptor_index: 0,
            // 純粋音源: note を受け、 audio を出す。 note 出力は持たない。
            // audio を加工しない (= audio 入力なし) ので instrument 扱い。
            has_note_input: true,
            has_note_output: false,
            has_audio_output: true,
            has_audio_input: false,
            has_video_input: false,
            has_video_output: false,
            has_embedded_gui: false,
        },
        PluginEntry {
            id: BUILTIN_ID_VOICEVOX.to_string(),
            format: PluginFormat::Builtin,
            name: "VOICEVOX (builtin)".to_string(),
            vendor: "daw_01".to_string(),
            version: version.to_string(),
            features: {
                let mut f = instrument_features.clone();
                f.push("vocal".to_string());
                f
            },
            path: PathBuf::from(BUILTIN_ID_VOICEVOX),
            descriptor_index: 0,
            // 純粋音源 (歌唱合成): note を受け、 audio を出す。
            // audio を加工しない (= audio 入力なし) ので instrument 扱い。
            has_note_input: true,
            has_note_output: false,
            has_audio_output: true,
            has_audio_input: false,
            has_video_input: false,
            has_video_output: false,
            has_embedded_gui: false,
        },
        PluginEntry {
            id: BUILTIN_ID_FM4.to_string(),
            format: PluginFormat::Builtin,
            name: "FM4 (builtin)".to_string(),
            vendor: "daw_01".to_string(),
            version: version.to_string(),
            features: instrument_features.clone(),
            path: PathBuf::from(BUILTIN_ID_FM4),
            descriptor_index: 0,
            // 純粋音源: note を受け、 audio を出す。
            has_note_input: true,
            has_note_output: false,
            has_audio_output: true,
            has_audio_input: false,
            has_video_input: false,
            has_video_output: false,
            has_embedded_gui: false,
        },
        PluginEntry {
            id: BUILTIN_ID_PIANO.to_string(),
            format: PluginFormat::Builtin,
            name: "Piano (builtin)".to_string(),
            vendor: "daw_01".to_string(),
            version: version.to_string(),
            features: instrument_features,
            path: PathBuf::from(BUILTIN_ID_PIANO),
            descriptor_index: 0,
            // 純粋音源: note を受け、 audio を出す。
            has_note_input: true,
            has_note_output: false,
            has_audio_output: true,
            has_audio_input: false,
            has_video_input: false,
            has_video_output: false,
            has_embedded_gui: false,
        },
        // (talk) 字幕(テキスト表示)デバイス。video overlay marker。挿さっている
        // トラックの `ClipContent::Text` だけが画面に出る (`text_compose` が gate)。
        // video in/out を立てて audio engine / plugin host から skip させる。
        PluginEntry {
            id: SUBTITLE_ID.to_string(),
            format: PluginFormat::Builtin,
            name: "字幕 (builtin)".to_string(),
            vendor: "daw_01".to_string(),
            version: version.to_string(),
            features: vec![
                "video-overlay".to_string(),
                "text".to_string(),
            ],
            path: PathBuf::from(SUBTITLE_ID),
            descriptor_index: 0,
            has_note_input: false,
            has_note_output: false,
            has_audio_output: false,
            has_audio_input: false,
            has_video_input: true,
            has_video_output: true,
            has_embedded_gui: false,
        },
    ];
    // docs/plan_video_fx.md §9: 内蔵映像効果 (`builtin.video.*`) を
    // SSoT (`crate::video_fx` カタログ) から列挙する。映像 device は GUI 描画パスで
    // 処理されるため audio/note port は全 false、video in/out を立てる。これにより
    // engine の `process_track_owned` は `plugin_refs` (device_id → entry) に無い device として
    // skip し (= 音声バス素通り)、plugin host へは load 要求が飛ばない (daw_gui 側で抑止)。
    for def in crate::video_fx::builtin_video_fx() {
        entries.push(PluginEntry {
            id: def.id.to_string(),
            format: PluginFormat::Builtin,
            name: def.name.to_string(),
            vendor: "daw_01".to_string(),
            version: version.to_string(),
            features: vec![
                "video-effect".to_string(),
                def.category.feature_tag().to_string(),
            ],
            path: PathBuf::from(def.id),
            descriptor_index: 0,
            has_note_input: false,
            has_note_output: false,
            has_audio_output: false,
            has_audio_input: false,
            has_video_input: true,
            has_video_output: true,
            has_embedded_gui: false,
        });
    }
    entries
}

/// 同じ class は、先に見つけた 1 つだけを使う (VST3 Developer Portal「Plug-in Locations」: 「First found plug-in (for a given
/// Processor UID) has to be used.」)。
pub fn first_of_each_vst3_class(entries: Vec<PluginEntry>) -> Vec<PluginEntry> {
    let mut used: HashMap<String, PathBuf> = HashMap::new();
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.format == PluginFormat::Vst3
            && let Some(first) = used.insert(entry.id.clone(), entry.path.clone())
        {
            tracing::info!(name = %entry.name, used = %first.display(), hidden = %entry.path.display(), "same VST3 class found twice");
            used.insert(entry.id, first);
            continue;
        }
        out.push(entry);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 旧 cache (`has_embedded_gui` フィールドが無い) は **true** に load される。
    ///
    /// serde の既定 `false` のままだと、次の rescan が終わるまで **全 plugin の
    /// チェーン行ボタンが param パネルに化けてエディタ窓を開けなくなる**。ここを
    /// 取り違えても型は通り、テストが無ければ実機で初めて気付く。
    #[test]
    fn missing_has_embedded_gui_loads_as_true() {
        let json = r#"{
            "id": "com.example.synth",
            "format": "Vst3",
            "name": "Synth",
            "path": "synth.vst3",
            "descriptor_index": 0,
            "has_note_input": true,
            "has_audio_output": true
        }"#;
        let entry: PluginEntry = serde_json::from_str(json).expect("v4 cache entry");
        assert!(entry.has_embedded_gui, "未 probe の entry は楽観的に GUI あり扱い");
        assert!(!entry.has_audio_input, "他の bool は従来どおり false 既定");
    }

    /// 前に読めていたファイルは、1 度読めなくても、読めるまで使える。そのために起動のたびに探し直さない。消えたファイルは外す。
    #[test]
    fn a_plugin_that_could_be_read_before_stays_usable() {
        use crate::unreadable_plugin::{FileStamp, ScanProblem};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("slow.clap");
        std::fs::write(&file, "").unwrap();
        let entry = |name: &str| PluginEntry { id: "slow".into(), name: name.into(), path: file.clone(), ..builtin_descriptors()[0].clone() };
        let entry = |name: &str| PluginEntry { format: PluginFormat::Clap, has_embedded_gui: false, ..entry(name) };
        let hung = || UnreadablePlugin {
            format: PluginFormat::Clap,
            path: file.clone(),
            file: file.clone(),
            stamp: FileStamp::of(&file),
            problem: ScanProblem::Hung,
            ids: Vec::new(),
        };
        let scanned = |entries, unreadable| PluginDatabase::new(entries, None, PORT_PROBE_VERSION).with_unreadable(unreadable);

        let old = PluginDatabase::new(vec![entry("before")], None, PORT_PROBE_VERSION - 1);
        let mut first = scanned(vec![], vec![hung()]);
        first.inherit_unreadable(&old, &[]);
        assert!(first.find_by_id("slow").is_some_and(|e| e.has_embedded_gui), "古い版が「窓が無い」と読んでいても、開ける");
        assert!(!first.needs_port_probe());
        // 次の自動の走査は飛ばす。
        let mut second = scanned(vec![], vec![]);
        second.inherit_unreadable(&first, std::slice::from_ref(&file));
        assert!(second.find_by_id("slow").is_some() && second.still_lists(&second.unreadable()[0]));
        assert!(!second.needs_port_probe());

        let mut read = scanned(vec![entry("after")], vec![]);
        read.inherit_unreadable(&second, &[]);
        assert_eq!(read.entries().iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["after"]);
        assert!(read.unreadable().is_empty());

        std::fs::remove_file(&file).unwrap();
        assert!(second.needs_port_probe());
        let mut gone = scanned(vec![], vec![]);
        gone.inherit_unreadable(&second, &[]);
        assert!(gone.entries().is_empty() && gone.unreadable().is_empty());
    }

    #[test]
    fn find_by_id_hit() {
        let db = PluginDatabase::new(
            vec![PluginEntry {
                id: "com.example.foo".into(),
                format: PluginFormat::Clap,
                name: "Foo".into(),
                vendor: "Example".into(),
                version: "1.0".into(),
                features: vec!["instrument".into()],
                path: PathBuf::from("/usr/lib/clap/foo.clap"),
                descriptor_index: 0,
                has_note_input: false,
                has_note_output: false,
                has_audio_output: true,
                // instrument: audio を生成するだけで加工しない。
                has_audio_input: false,
                has_video_input: false,
                has_video_output: false,
                has_embedded_gui: false,
            }],
            Some(42),
            0,
        );
        assert_eq!(
            db.find_by_id("com.example.foo").map(|e| e.name.as_str()),
            Some("Foo")
        );
    }

    #[test]
    fn find_by_id_miss() {
        let db = PluginDatabase::default();
        assert!(db.find_by_id("missing").is_none());
    }

    /// id の索引は entries を書き換える口 (JSON からの読み込み / `update_entry` / `ensure_builtins`) の後も
    /// 前から探したときと同じ答えを返す (同じ id が 2 つあれば先頭)。
    #[test]
    fn find_by_id_follows_every_way_entries_change() {
        let entry = |id: &str, name: &str| PluginEntry {
            id: id.into(),
            format: PluginFormat::Clap,
            name: name.into(),
            vendor: String::new(),
            version: String::new(),
            features: vec![],
            path: PathBuf::from("x.clap"),
            descriptor_index: 0,
            has_note_input: false,
            has_note_output: false,
            has_audio_output: true,
            has_audio_input: false,
            has_video_input: false,
            has_video_output: false,
            has_embedded_gui: false,
        };
        let json = serde_json::to_string(&PluginDatabase::new(vec![entry("a", "A1"), entry("b", "B"), entry("a", "A2")], None, 3))
            .expect("serialize");
        let mut db: PluginDatabase = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(db.port_probe_version(), 3);
        let lv2 = PluginEntry { format: PluginFormat::Lv2, ..entry("l", "L") };
        assert!(PluginDatabase::new(vec![lv2], None, 3).needs_port_probe(), "LV2 しか無くても、古い一覧は読み直す");
        assert!(!PluginDatabase::new(builtin_descriptors(), None, 0).needs_port_probe());
        assert_eq!(db.find_by_id("a").map(|e| e.name.as_str()), Some("A1"), "同じ id は先頭");
        db.update_entry(1, |e| e.id = "c".into());
        assert!(db.find_by_id("b").is_none(), "変えた前の id では引けない");
        assert_eq!(db.find_by_id("c").map(|e| e.name.as_str()), Some("B"));
        db.ensure_builtins();
        assert_eq!(db.find_by_id("c").map(|e| e.name.as_str()), Some("B"), "builtin を先頭に注入しても位置が追従");
        assert!(db.find_by_id(BUILTIN_ID_VOICEVOX).is_some());
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.json");
        let db = PluginDatabase::new(
            vec![PluginEntry {
                id: "com.test.x".into(),
                format: PluginFormat::Clap,
                name: "X".into(),
                vendor: String::new(),
                version: "0.1.0".into(),
                features: vec![],
                path: PathBuf::from("/tmp/x.clap"),
                descriptor_index: 2,
                has_note_input: false,
                has_note_output: false,
                has_audio_output: true,
                // 外部 audio エフェクト (audio in/out)。
                has_audio_input: true,
                has_video_input: false,
                has_video_output: false,
                has_embedded_gui: false,
            }],
            Some(100),
            0,
        );
        db.save_to_file(&path).unwrap();
        let loaded = PluginDatabase::load_from_file(&path).unwrap().unwrap();
        // load_from_file re-injects builtins, so compare against the
        // expected sanitised shape rather than the raw saved entries.
        let mut expected = db.clone();
        expected.ensure_builtins();
        assert_eq!(loaded.entries(), expected.entries());
        assert_eq!(loaded.scanned_at(), db.scanned_at());
        // The original external entry survives the round-trip.
        assert!(loaded.find_by_id("com.test.x").is_some());
    }

    /// 同じ VST3 を 2 つ載せたままの、前の版の控え。
    #[test]
    fn a_cache_with_the_same_vst3_twice_loads_with_the_first_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.json");
        let at = |path: &str| PluginEntry { format: PluginFormat::Vst3, id: "AA".into(), path: path.into(), ..builtin_descriptors().remove(0) };
        PluginDatabase::new(vec![at("/first.vst3"), at("/second.vst3")], None, PORT_PROBE_VERSION).save_to_file(&path).unwrap();
        let loaded = PluginDatabase::load_from_file(&path).unwrap().unwrap();
        let paths: Vec<_> = loaded.entries().iter().filter(|e| e.id == "AA").map(|e| e.path.as_path()).collect();
        assert_eq!(paths, [Path::new("/first.vst3")]);
    }

    #[test]
    fn load_missing_file_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.json");
        assert!(PluginDatabase::load_from_file(&path).unwrap().is_none());
    }

    #[test]
    fn ensure_builtins_injects_voicevox() {
        // 空 DB (= builtin 無しの古い cache 相当) に注入すると VOICEVOX /
        // Silence が現れる。これが無いと vocal track のロードが失敗する。
        let mut db = PluginDatabase::default();
        assert!(db.find_by_id(BUILTIN_ID_VOICEVOX).is_none());
        db.ensure_builtins();
        let e = db
            .find_by_id(BUILTIN_ID_VOICEVOX)
            .expect("voicevox present after ensure_builtins");
        assert_eq!(e.format, PluginFormat::Builtin);
        assert!(db.find_by_id(BUILTIN_ID_SILENCE).is_some());
    }

    #[test]
    fn ensure_builtins_is_idempotent() {
        // 二度呼んでも builtin が重複しない (format で除外してから再注入)。
        let mut db = PluginDatabase::default();
        db.ensure_builtins();
        let n = db.entries().len();
        db.ensure_builtins();
        assert_eq!(db.entries().len(), n);
    }

    #[test]
    fn save_to_file_excludes_builtins() {
        // builtin を載せた DB を save しても、ディスクには外部 plugin だけが
        // 残る (builtin はコードが SSoT)。load は ensure_builtins で復元する。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.json");
        let mut db = PluginDatabase::new(
            vec![PluginEntry {
                id: "com.test.x".into(),
                format: PluginFormat::Clap,
                name: "X".into(),
                vendor: String::new(),
                version: "0.1.0".into(),
                features: vec![],
                path: PathBuf::from("/tmp/x.clap"),
                descriptor_index: 0,
                has_note_input: false,
                has_note_output: false,
                has_audio_output: true,
                // 外部 audio エフェクト (audio in/out)。
                has_audio_input: true,
                has_video_input: false,
                has_video_output: false,
                has_embedded_gui: false,
            }],
            Some(1),
            0,
        );
        db.ensure_builtins();
        db.save_to_file(&path).unwrap();
        // Inspect the raw on-disk JSON: builtins must be excluded from
        // persistence (load_from_file re-injects them, so we can't check
        // via the loaded DB).
        let on_disk: PluginDatabase =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(on_disk.find_by_id(BUILTIN_ID_VOICEVOX).is_none());
        assert!(on_disk.find_by_id(BUILTIN_ID_SILENCE).is_none());
        assert_eq!(on_disk.entries().len(), 1);
        assert_eq!(on_disk.entries()[0].id, "com.test.x");
        // After load the external entry is still present alongside builtins.
        let loaded = PluginDatabase::load_from_file(&path).unwrap().unwrap();
        assert!(loaded.find_by_id("com.test.x").is_some());
        assert!(loaded.find_by_id(BUILTIN_ID_VOICEVOX).is_some());
    }
}
