//! チェーン上の plugin 1 個 ([`PluginInstance`]) の型と、blob を構造的に除外する手書きの
//! bincode 表現。
//!
//! `Track.devices` / `Song.master_fx_chain` の要素として `LoadSong` の wire を渡るので
//! `common/build.rs` の `WIRE_SOURCES` に登録している (不変条件 7)。

use serde::{Deserialize, Serialize};

use super::{AutomationTarget, AuxInputRoute, AuxOutputRoute, base64_opt};
use crate::plugin_format::PluginFormat;

/// Reference to a plugin loaded on a track, with the opaque state blob the
/// plugin itself produced (CLAP `clap_plugin_state.save` or VST3
/// `IComponent::getState`). Paths are NOT stored — `(format, plugin_id)`
/// is resolved through `plugin_db::PluginDatabase` at load time, keeping
/// projects portable across machines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInstance {
    /// v29: Song-global の安定 device id (`Song.next_device_id` 採番、`0` =
    /// 未採番 sentinel)。IPC / automation / plugin host bookkeeping / shmem 名
    /// / worker dispatch のアドレスはすべてこの id。chain 内 index は表示順序
    /// のみ (`docs/plan_arch_refactor.md` §1)。
    #[serde(default)]
    pub id: u64,
    /// CLAP stable id (reverse-DNS) or VST3 class UUID rendered as hex.
    pub plugin_id: String,
    /// Which backend created this plugin. Defaults to CLAP for projects
    /// saved before VST3 support existed.
    #[serde(default)]
    pub format: PluginFormat,
    /// r.md #165: プラグインの表示名 (書いた PC の plugin DB の名前の写し)。この PC に入っていない plugin を開いたとき、
    /// plugin DB からは名前を引けない (VST3 の `plugin_id` は class UUID の hex) ので、ファイルに残しておく。
    /// 書くのはファイルへ書く口だけ (daw_gui の `stamp_plugin_names`)、名前を引く口は `resolve_plugin_name`
    /// (DB の名前が先、これは代わり)。空 = 不明 (この版より前のファイル)。wire (LoadSong) には載せない (engine は使わない)。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "base64_opt"
    )]
    /// D2 (r.md #8): `Arc<[u8]>` で保持し undo snapshot 間で共有 (= `Song::clone`
    /// が plugin state を毎回コピーしない)。 plugin が serialize した不透明 state で
    /// undo の編集対象ではないので共有して安全。
    pub state: Option<std::sync::Arc<[u8]>>,
    /// VST3 の画面側 (controller) が自分だけで持つ設定 (`IEditController::getState`)。発音側と別の部品のときだけ。
    /// `state` に混ぜない: この欄を知らない版は読み飛ばして `state` だけを戻せる。wire (LoadSong) には載せない。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "base64_opt"
    )]
    pub controller_state: Option<std::sync::Arc<[u8]>>,
    /// param の番号と、プラグインの中での名前の対応。番号がプラグインの版で変わりうる形式 (LV2) だけ。曲の中の参照
    /// (レーン・変調・MIDI) は番号のままで、host がこの対応から行き先を引く。空 = 控えの無い曲 (host の付けた番号のまま)。
    /// 設定と一緒に host から受け取る。wire (LoadSong) には載せない。
    #[serde(default = "no_param_keys", skip_serializing_if = "<[ParamKey]>::is_empty", with = "param_keys")]
    pub param_keys: std::sync::Arc<[ParamKey]>,
    /// Consumer A (旧 sidechain、 docs/plan_modulation.md §1): aux 入力ポート
    /// ごとのルート。 各 entry は plugin の `is_main=false` aux input port
    /// index → `AudioTap`。 `None` (or 不足 index) はそのポートを無音に。
    /// `Vec` 長 = user が配線した aux port 数 (plugin の実 port 数より短くて
    /// よい — 末尾は無音)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_inputs: Vec<Option<AuxInputRoute>>,
    /// Consumer B (パラアウト、 docs/plan_paraout.md): aux **出力**ポートごとの
    /// ルート。 各 entry は plugin の `is_main=false` aux output port index →
    /// `AuxOutputRoute { dest_track }`。 `None` (or 不足 index) はそのポートを
    /// どこにも流さない (= 業界標準: 未振分け aux 出力は無音)。 `Vec` 長 = user が
    /// 配線した aux port 数 (plugin の実 port 数より短くてよい)。 旧 file には
    /// 無いので `#[serde(default)]` で forward-migrate (空)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_outputs: Vec<Option<AuxOutputRoute>>,
    /// パラアウト (docs/plan_paraout.md): how many `is_main=false` audio output
    /// ports this plugin actually declares (reported by the plugin host at load
    /// via `SlotPluginLoaded`, cached here so it survives reorder and is known
    /// on project reopen). The GUI uses it to know how many child tracks to
    /// create on "explode" and how many routing rows to show. `0` = the common
    /// single-output plugin. Distinct from `aux_outputs.len()` (= how many
    /// ports the user has wired). daw_audio ignores it (it routes via
    /// `aux_outputs` + the plugin host's `aux_out_active`).
    #[serde(default)]
    pub aux_output_count: u8,
    /// r.md #110: `is_main=false` な audio **入力** port の数 (`aux_output_count` と対称、
    /// host が `SlotPluginLoaded` で報告)。 inspector はこれが 1 以上の device にだけ
    /// sidechain (SC) 制御を出す。 engine は `aux_inputs` の配線だけを見る。
    #[serde(default)]
    pub aux_input_count: u8,
    /// v23: この device の port 構成。役割導出の入力。
    #[serde(default)]
    pub ports: crate::port_config::PortConfig,
    /// (r.md #5 ARA2) ARA ドキュメントアーカイブ = プラグインがシリアライズした
    /// 編集状態 (Melodyne のピッチ修正等)。ホストが instance ごとに保持し、
    /// プロジェクトには base64 で保存、ロード時にプラグインへ送り返して編集を
    /// 復元する。`state` (CLAP/VST3 own state) とは独立。
    #[serde(default, skip_serializing_if = "Option::is_none", with = "base64_opt")]
    /// D2 (r.md #8): `Arc<[u8]>` で保持し undo snapshot 間で共有 (Melodyne 等の
    /// ARA アーカイブは MB 級で undo の編集対象でないため)。
    pub ara_archive: Option<std::sync::Arc<[u8]>>,
    /// v43 (r.md #132 残件): `ara_archive` の **目次** — 中にある object (audio source / audio modification) の
    /// 今の id と、アーカイブに書かれている id (`crate::ara_ids::AraArchiveEntry`)。 plug-in host がアーカイブと
    /// 一緒に報告し、旧ファイルの読み込みで作る (v41 以前は旧 persistent id の読み替え、v42 はトラックの document
    /// から)。 document を組むときに `SetupAraDocument.archive_ids` で送り、目次にある object だけをアーカイブから
    /// restore する (無い object は写した元から始められる)。 アーカイブと必ず一緒に置き換える / 捨てる
    /// ([`Self::set_ara_archive`] / [`Self::drop_ara_archive`])。 wire (LoadSong) には載せない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ara_archive_ids: Vec<crate::ara_ids::AraArchiveEntry>,
    /// r.md #36: このプラグインのエディタ窓では **キーを一切横取りしない**
    /// (= REAPER の 「Send all keyboard input to plug-in」)。
    ///
    /// 既定 `false` = 転送対象のキー (Space での再生 / 停止など) はプラグインより先にホストが取る。
    /// プラグインのテキスト欄に Space を打つときなどは、ここを `true` にして全キーを譲る。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_all_keys_to_plugin: bool,
    /// r.md #105: この device を **信号経路から外す** (Live の device off / Bitwig の
    /// power ボタン / REAPER の bypass)。`true` の間、 engine はこの device を dispatch
    /// せず、 音声も MIDI も手前の状態のまま次の device へ流れる (= pass-through)。
    /// 報告 latency も 0 扱いで PDC から外れる。 映像 FX も同じフラグで解決から外れる。
    /// プラグイン instance 自体は host に生きたまま (GUI は開ける、 state も保つ)。
    /// project に保存し undo 対象 (= 「作った中身」)。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bypassed: bool,
    /// r.md #151: 原音との混ぜ具合 (`0.0` = 原音だけ、`1.0` = エフェクト後だけ。[`super::device_mix`])。
    /// 音声入力を持つ device だけが意味を持つ。automation / 変調の対象 (`TrackBuiltinParam::DeviceMix`)。
    #[serde(default = "super::device_mix::full", skip_serializing_if = "super::device_mix::is_full")]
    pub mix: f32,
    /// **音声入力も持つ楽器** (VCV Rack 2 等): 自分を楽器と名乗り、main の音声入力も持つ。port だけではエフェクトと
    /// 見分けが付かないので、名乗りをここに写す (daw_gui が読み込み確定時にプラグイン DB から決める)。音声入力の
    /// 無い楽器は port で分かるので立てない。焼き込みの境界 ([`super::after_instrument_index`]) が引く。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hybrid_instrument: bool,
    /// 内蔵シンセに最後に読み込んだ音色 (名前の表示と「変えたか」の印のためだけ。鳴らす値は [`Self::param_values`])。`None` =
    /// 挿したまま。値の写しを持つので、音色のファイルを消しても曲の側は変わらない。wire (LoadSong) には載せない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<Box<LoadedPreset>>,
    /// 最後に読み込んだ、プラグイン自身のプリセット。`state` が無いうちは、載せるときにこれを読み込ませる。履歴の曲どうしで
    /// 違えば `state` も別の音の物なので、host から取った設定は同じ番号の曲にだけ書く。wire (LoadSong) には載せない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<Box<crate::plugin_preset::LoadedSound>>,
    /// 内蔵シンセと内蔵映像効果の全 param の値 (param id → 値。単位は `PluginParam` レーンと同じで、シンセは実値、
    /// 映像効果は 0..=1)。他の plugin では空 (値は plugin 自身の `state`)。挿したとき ([`Self::with_ports`]) と読み込み時に
    /// 全部埋めるので、既定値のままの param も保存される。オートメーションのレーンがあればレーンの値が優先。書くのは
    /// [`super::Song::set_own_param`] (レーンの既定値と揃える)。
    #[serde(default, alias = "video_params", skip_serializing_if = "std::collections::BTreeMap::is_empty", with = "param_pairs")]
    pub param_values: std::collections::BTreeMap<u32, f64>,
}

/// param の番号と名前 (LV2 のポートの symbol)。
pub type ParamKey = (u32, String);

fn no_param_keys() -> std::sync::Arc<[ParamKey]> {
    std::sync::Arc::default()
}

/// [`PluginInstance::param_keys`] を `[[番号, 名前], ..]` で保存する。
mod param_keys {
    use std::sync::Arc;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::ParamKey;

    pub(super) fn serialize<S: Serializer>(keys: &Arc<[ParamKey]>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(keys.iter())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<[ParamKey]>, D::Error> {
        Ok(Vec::<ParamKey>::deserialize(d)?.into())
    }
}

/// [`PluginInstance::preset`]。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedPreset {
    /// 自分の音色の id (付属の音色は `None` で、名前が住所)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<crate::recovery::DocId>,
    /// 読み込んだときの名前。自分の音色は今の名前を `id` で引き、これはファイルが無いときに出す。
    pub name: String,
    /// 読み込んだときの値 (添字 = param id)。
    pub values: Vec<f32>,
}

/// 番号 → 値の表を `[[番号, 値], ..]` で保存する。`Device` は untagged の fallback を持つので、JSON の object にすると
/// 文字列になった番号の key を数へ戻せず、保存した曲が開けなくなる。
mod param_pairs {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(map: &BTreeMap<u32, f64>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(map)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<u32, f64>, D::Error> {
        Ok(Vec::<(u32, f64)>::deserialize(d)?.into_iter().collect())
    }
}

impl PluginInstance {
    pub fn new(plugin_id: String, format: PluginFormat) -> Self {
        Self::with_ports(plugin_id, format, crate::port_config::PortConfig::default())
    }

    /// param の値を Song が持つか (内蔵のもの。[`Self::param_values`])。`false` = plugin 自身が値を持ち、`state`
    /// で保存する (レーンは上書きするだけ)。
    #[must_use]
    pub fn song_owns_param_values(&self) -> bool {
        self.format == PluginFormat::Builtin
    }

    /// 読み込んだプリセットの番号 (無ければ 0)。
    #[must_use]
    pub fn sound_id(&self) -> u64 {
        self.sound.as_ref().map_or(0, |s| s.id)
    }

    /// プリセット `addr` を読み込んだことにする。前の音の設定は捨てる。
    pub fn take_sound(&mut self, addr: crate::plugin_preset::PresetAddr) {
        self.sound = Some(Box::new(crate::plugin_preset::LoadedSound::new(addr)));
        (self.state, self.controller_state) = (None, None);
    }

    /// 何かつながっているサイドチェインの口 (bit n = `aux_inputs[n]`)。host は、動かす入力をこれで決める。
    #[must_use]
    pub fn wired_aux_inputs(&self) -> u8 {
        let wired = self.aux_inputs.iter().take(8).enumerate().filter(|(_, route)| route.is_some());
        wired.fold(0, |mask, (port, _)| mask | 1 << port)
    }

    /// プラグインが今書いた ARA アーカイブ (中にある object の今の persistent id `ids`) で置き換える。
    pub fn set_ara_archive(&mut self, archive: std::sync::Arc<[u8]>, ids: Vec<String>) {
        self.ara_archive = Some(archive);
        self.ara_archive_ids = ids.into_iter().map(crate::ara_ids::AraArchiveEntry::stored).collect();
    }

    /// ARA アーカイブを捨てる (読み替え表も一緒に)。 捨てたら `true`。
    pub fn drop_ara_archive(&mut self) -> bool {
        self.ara_archive_ids.clear();
        self.ara_archive.take().is_some()
    }

    pub fn with_ports(
        plugin_id: String,
        format: PluginFormat,
        ports: crate::port_config::PortConfig,
    ) -> Self {
        let mut inst = Self {
            id: 0,
            plugin_id,
            format,
            name: String::new(),
            state: None,
            controller_state: None,
            param_keys: no_param_keys(),
            aux_inputs: Vec::new(),
            aux_outputs: Vec::new(),
            aux_output_count: 0,
            aux_input_count: 0,
            ports,
            ara_archive: None,
            ara_archive_ids: Vec::new(),
            send_all_keys_to_plugin: false,
            bypassed: false,
            mix: 1.0,
            hybrid_instrument: false,
            preset: None,
            sound: None,
            param_values: std::collections::BTreeMap::new(),
        };
        inst.complete_param_values();
        inst
    }

    /// 内蔵シンセ FM4 か。
    #[must_use]
    pub fn is_fm4(&self) -> bool {
        self.plugin_id == crate::plugin_db::BUILTIN_ID_FM4
    }

    /// 内蔵音源の param の表 (静的に決まっている)。ほかの device は `None`。
    #[must_use]
    pub fn builtin_param_table(&self) -> Option<&'static [crate::protocol::PluginParamInfo]> {
        match self.plugin_id.as_str() {
            crate::plugin_db::BUILTIN_ID_FM4 => Some(crate::fm4::param_table()),
            crate::plugin_db::BUILTIN_ID_PIANO => Some(crate::piano::param_table()),
            _ => None,
        }
    }

    /// [`Self::param_values`] を param の表に揃える: 無い param は既定値で足し、壊れた値は直し、表に無い id は捨てる。
    pub fn complete_param_values(&mut self) {
        if let Some(table) = self.builtin_param_table() {
            self.complete_from(table.iter().map(|p| (p.id, p.min_value, p.max_value, p.default_value)));
        } else {
            let params = crate::video_fx::def_by_id(&self.plugin_id).map_or(&[][..], |d| d.params);
            self.complete_from(params.iter().map(|p| (p.id, 0.0, 1.0, p.kind.default_norm())));
        }
    }

    /// `table` = (param id, 最小, 最大, 既定値)。
    fn complete_from(&mut self, table: impl Iterator<Item = (u32, f64, f64, f64)>) {
        let old = std::mem::take(&mut self.param_values);
        self.param_values = table
            .map(|(id, min, max, default)| (id, old.get(&id).filter(|v| v.is_finite()).map_or(default, |v| v.clamp(min, max))))
            .collect();
    }

    /// `lanes` が決めている値を [`Self::param_values`] へ写す。同じ param のレーンが複数あれば、先頭の有効なもの
    /// (有効なものが無ければ先頭)。
    pub(super) fn bake_lane_values(&mut self, lanes: &[super::AutomationLane]) {
        if !self.song_owns_param_values() {
            return;
        }
        self.complete_param_values();
        // 後ろから書くので、同じ組の中では先頭が残る。無効なものを先に書く。
        for enabled in [false, true] {
            for lane in lanes.iter().rev().filter(|l| l.enabled == enabled) {
                if let AutomationTarget::PluginParam { device_id, param_id, .. } = lane.target
                    && device_id == self.id
                    && let Some(v) = self.param_values.get_mut(&param_id)
                {
                    *v = lane.default_value;
                }
            }
        }
        // 写した値を値域に収める。
        self.complete_param_values();
    }

    /// 値を持つだけのレーンにあった値を自分へ写し、そのレーンを消す (v53 までのファイルとクリップボード)。クリップの
    /// あるレーン・色を付けたレーンは残す。
    pub fn adopt_lane_values(&mut self, lanes: &mut Vec<super::AutomationLane>) {
        self.bake_lane_values(lanes);
        lanes.retain(|l| {
            let AutomationTarget::PluginParam { device_id, param_id, .. } = l.target else { return true };
            let held = device_id == self.id && self.param_values.contains_key(&param_id);
            !held || !l.clips.is_empty() || !l.session_clips.is_empty() || l.color.is_some()
        });
    }
}

/// wire (bincode / IPC) 表現は手書きで、`state` / `controller_state` / `ara_archive` の MB 級 blob と `param_keys` を
/// **構造的に除外**する (`docs/plan_arch_refactor.md` §2)。 アーカイブの読み替え表 `ara_archive_ids` も
/// アーカイブと一緒に `SetupAraDocument` が運ぶので載せない (表示名 `name` も、engine は使わないので載せない。音色の名前 `preset` も同じ)。
/// ドキュメント (serde / JSON 保存) はどれも base64 で保持し、blob が必要な IPC
/// 操作は専用メッセージ (`SetSlotPlugin.initial_state` /
/// `SetupAraDocument.archive` / `AllPluginStates`) が個別に運ぶ。これで
/// `LoadSong` は plugin state / ARA アーカイブの肥大に依らず常に小さく、
/// 16MB wire 上限に構造的に到達しない。encode / decode の field 順は一致
/// させること (id → plugin_id → format → aux_inputs → aux_outputs →
/// aux_output_count → ports → send_all_keys_to_plugin → bypassed → aux_input_count → mix →
/// hybrid_instrument → param_values)。
impl bincode::Encode for PluginInstance {
    fn encode<E: bincode::enc::Encoder>(
        &self,
        encoder: &mut E,
    ) -> Result<(), bincode::error::EncodeError> {
        self.id.encode(encoder)?;
        self.plugin_id.encode(encoder)?;
        self.format.encode(encoder)?;
        self.aux_inputs.encode(encoder)?;
        self.aux_outputs.encode(encoder)?;
        self.aux_output_count.encode(encoder)?;
        self.ports.encode(encoder)?;
        self.send_all_keys_to_plugin.encode(encoder)?;
        self.bypassed.encode(encoder)?;
        self.aux_input_count.encode(encoder)?;
        self.mix.encode(encoder)?;
        self.hybrid_instrument.encode(encoder)?;
        self.param_values.encode(encoder)
    }
}

impl<Ctx> bincode::Decode<Ctx> for PluginInstance {
    fn decode<D: bincode::de::Decoder<Context = Ctx>>(
        decoder: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self {
            id: bincode::Decode::decode(decoder)?,
            plugin_id: bincode::Decode::decode(decoder)?,
            format: bincode::Decode::decode(decoder)?,
            name: String::new(),
            state: None,
            controller_state: None,
            param_keys: no_param_keys(),
            aux_inputs: bincode::Decode::decode(decoder)?,
            aux_outputs: bincode::Decode::decode(decoder)?,
            aux_output_count: bincode::Decode::decode(decoder)?,
            ports: bincode::Decode::decode(decoder)?,
            ara_archive: None,
            ara_archive_ids: Vec::new(),
            send_all_keys_to_plugin: bincode::Decode::decode(decoder)?,
            bypassed: bincode::Decode::decode(decoder)?,
            aux_input_count: bincode::Decode::decode(decoder)?,
            mix: bincode::Decode::decode(decoder)?,
            hybrid_instrument: bincode::Decode::decode(decoder)?,
            preset: None,
            sound: None,
            param_values: bincode::Decode::decode(decoder)?,
        })
    }
}

impl<'de, Ctx> bincode::BorrowDecode<'de, Ctx> for PluginInstance {
    fn borrow_decode<D: bincode::de::BorrowDecoder<'de, Context = Ctx>>(
        decoder: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        <Self as bincode::Decode<Ctx>>::decode(decoder)
    }
}
