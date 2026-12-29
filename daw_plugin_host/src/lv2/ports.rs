//! LV2 プラグインのポート構成 (TTL に書かれたもの。インスタンスを作らずに読める)。
//!
//! 一次情報: `lv2core.ttl` (ポートの class / property / designation)、`atom.ttl` (`atom:supports`)、
//! `resize-port.ttl` (`rsz:minimumSize`)、`port-groups.ttl` (`pg:group` / `mainInput` / `mainOutput` / `sideChainOf`)、`port-props.ttl` (`pprops:notOnGUI` / `notAutomatic`)。
//!
//! daw_01 の音の口との対応:
//! - 副入力 (sidechain) = `lv2:isSideChain` か `pg:sideChainOf` の付く AudioPort 入力と、`pg:mainInput` を名乗るプラグインの、
//!   ほかのグループの物 (JUCE の書き出しは、これでしか分からない。[`mark_side_chains`])。グループごとに 1 つの aux 入力 port。
//! - main の音声入力 = 残りの AudioPort 入力 (先頭から ch 0, 1, …)。
//! - main の音声出力 = `pg:mainOutput` のグループ。名乗らなければ、先頭の出力のグループ (グループが無ければ先頭の 2 本)。
//!   残りの出力は、グループごと (グループの無い物は 2 本ずつ) に 1 つのパラアウトの口。
//! - note の入力 / 出力 = `midi:MidiEvent` を `atom:supports` する AtomPort (それぞれ最初の 1 つ)。
//! - param = 指定 (designation) の無い ControlPort 入力と、`patch:writable` の数値の property ([`super::patch`])。番号は
//!   [`ParamIds`] が決める。
//!
//! audio thread が毎 buffer 見るポートは、読むときに一覧 (`freewheel_inputs` / `control_outputs` …) にしておく
//! (全ポートを毎 buffer 舐めない — プラグインによっては数百ある)。

use std::ffi::{CStr, CString};

use anyhow::{Context, Result};

use common::model::ParamKey;
use common::protocol::{PluginParamInfo, plugin_param_flags};

use crate::process_scaffold::ParamMap;

use super::ffi::{self, LilvPlugin, LilvPort};
use super::param_ids::{Numbered, ParamIds, property_id};
use super::patch::PropInfo;
use super::value_text::ValueText;
use super::world::{Lv2World, OwnedNode, node_f32, node_string};

/// atom ポートの既定の容量 (byte)。`rsz:minimumSize` がこれより大きければそちら。jalv の既定
/// (`jalv_update_port_buffer_size` の `buffer_size`、midi 用に 4096 × 型の数) と同じ桁。
pub const DEFAULT_ATOM_CAPACITY: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PortKind {
    Audio,
    Control { min: f32, max: f32, default: f32 },
    Atom { midi: bool, time: bool, patch: bool, capacity: usize },
    Cv,
    /// 型を知らないが接続が任意 (`lv2:connectionOptional`) のポート。NULL のまま走らせる (lv2core.ttl
    /// `connectionOptional`: 「the host MAY connect it to NULL」)。
    Unconnected,
}

/// ControlPort の指定 (`lv2:designation`) のうち、ホストが値を持つもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Designation {
    None,
    /// `lv2:freeWheeling` — 書き出し (offline) 中は 1。
    FreeWheeling,
    /// `lv2:enabled` — プラグイン自身のバイパス。プラグインの UI だけが動かす (daw_01 の bypass はホスト側で済ませる)。
    /// 既定は TTL によらず 1。
    Enabled,
    /// `lv2:latency` / `lv2:reportsLatency` — プラグインが出す latency (sample)。
    Latency,
}

#[derive(Debug, Clone)]
pub struct PortInfo {
    pub index: u32,
    pub symbol: CString,
    pub name: String,
    pub input: bool,
    pub kind: PortKind,
    pub designation: Designation,
    /// 副入力のポート。
    pub side_chain: bool,
    /// `pg:group` (グループの URI)。
    pub group: Option<String>,
    /// `lv2:integer` / `lv2:toggled` / `lv2:enumeration` — 離散値。
    pub stepped: bool,
    /// `lv2:sampleRate` — 範囲は sample rate の倍数 (読むときに掛けてある。sample rate が変われば読み直す)。
    pub sample_rate_relative: bool,
    pub not_on_gui: bool,
    pub not_automatic: bool,
    /// param の値の文字。
    pub value_text: ValueText,
}

impl PortInfo {
    pub fn is_param(&self) -> bool {
        self.input && matches!(self.kind, PortKind::Control { .. }) && self.designation == Designation::None
    }
}

/// プラグイン 1 つのポート構成。
#[derive(Debug, Clone, Default)]
pub struct PortLayout {
    /// ポートの index 順 (`ports[i].index == i`)。
    pub ports: Vec<PortInfo>,
    pub main_in: Vec<u32>,
    pub main_out: Vec<u32>,
    /// 副入力。port (グループ) ごとの、ポートの index。
    pub aux_in: Vec<Vec<u32>>,
    /// main より後ろの出力。口ごとの、ポートの index。
    pub aux_out: Vec<Vec<u32>>,
    pub midi_in: Option<u32>,
    pub midi_out: Option<u32>,
    pub latency_port: Option<u32>,
    /// 入力の制御ポート (param と designation の両方)。
    pub control_inputs: Vec<u32>,
    /// `lv2:freeWheeling` の入力 (ホストが値を決める)。
    pub freewheel_inputs: Vec<u32>,
    /// 出力の制御ポート (latency / メーター)。
    pub control_outputs: Vec<u32>,
    /// `time:Position` を受ける atom 入力がある。
    pub has_time_input: bool,
    /// `patch:writable` の数値。値の置き場は、ポートの後ろに続ける ([`Self::slot_count`])。
    pub props: Vec<PropInfo>,
    /// property の URID → 値の置き場。
    pub prop_slots: ParamMap<u32>,
    /// `patch:Set` を送る atom 入力 (`lv2:control` の指定が先)。
    pub patch_in: Option<u32>,
    pub ids: ParamIds,
}

impl PortLayout {
    /// TTL からポートを読む。ホストが扱えない必須ポート (知らない型) があれば Err。
    pub fn read(world: &Lv2World, plugin: *const LilvPlugin, sample_rate: f64) -> Result<Self> {
        let n = unsafe { ffi::lilv_plugin_get_num_ports(plugin) };
        let mut layout = PortLayout::default();
        let group = |which| world.objects(unsafe { ffi::lilv_plugin_get_uri(plugin) }, which).into_iter().next();
        let (main_input, main_output) = (group(world.nodes.main_input), group(world.nodes.main_output));
        let mut ports = Vec::with_capacity(n as usize);
        for index in 0..n {
            let port = unsafe { ffi::lilv_plugin_get_port_by_index(plugin, index) };
            anyhow::ensure!(!port.is_null(), "port {index} missing");
            ports.push(read_port(world, plugin, port, index, sample_rate)?);
        }
        mark_side_chains(&mut ports, main_input.as_deref());
        for info in ports {
            layout.classify(&info);
            layout.ports.push(info);
        }
        layout.split_outputs(main_output);
        layout.read_props(world, plugin);
        layout.number_params(&[]);
        Ok(layout)
    }

    fn read_props(&mut self, world: &Lv2World, plugin: *const LilvPlugin) {
        let takes_patch = |p: &&PortInfo| p.input && matches!(p.kind, PortKind::Atom { patch: true, .. });
        let mut inputs = self.ports.iter().filter(takes_patch);
        let is_control = |p: &&PortInfo| {
            let port = unsafe { ffi::lilv_plugin_get_port_by_index(plugin, p.index) };
            let designations = world.objects(unsafe { ffi::lilv_port_get_node(plugin, port) }, world.nodes.designation);
            designations.contains(&node_string(world.nodes.control))
        };
        let Some(port) = inputs.clone().find(is_control).or_else(|| inputs.next()).map(|p| p.index) else { return };
        self.patch_in = Some(port);
        self.props = PropInfo::read_all(world, plugin);
        self.prop_slots = (self.ports.len() as u32..).zip(&self.props).map(|(slot, p)| (p.urid, slot)).collect();
    }

    /// 値の置き場の数 (ポートと property)。
    pub fn slot_count(&self) -> usize {
        self.ports.len() + self.props.len()
    }

    /// 置き場 `slot` の property。
    pub fn prop(&self, slot: u32) -> Option<&PropInfo> {
        self.props.get((slot as usize).checked_sub(self.ports.len())?)
    }

    /// 音声出力を口に分ける。
    fn split_outputs(&mut self, main_output: Option<String>) {
        let mut buses: Vec<(Option<&String>, Vec<u32>)> = Vec::new();
        for p in self.ports.iter().filter(|p| !p.input && p.kind == PortKind::Audio) {
            let group = p.group.as_ref();
            let room = |(g, ports): &&mut (Option<&String>, Vec<u32>)| *g == group && (group.is_some() || ports.len() < 2);
            match buses.iter_mut().find(room) {
                Some((_, ports)) => ports.push(p.index),
                None => buses.push((group, vec![p.index])),
            }
        }
        let main = main_output.and_then(|main| buses.iter().position(|(g, _)| *g == Some(&main))).unwrap_or(0);
        if main < buses.len() {
            self.main_out = buses.remove(main).1;
        }
        // 1 本ずつのグループが 2 つだけなら、左右を別々に名乗っている (LSP の Phase Detector)。
        if let ([_], [(_, right)]) = (&self.main_out[..], &buses[..])
            && right.len() == 1
        {
            self.main_out.extend(buses.remove(0).1);
        }
        self.aux_out = buses.into_iter().map(|(_, ports)| ports).collect();
    }

    /// 曲に保存した対応 `saved` で、param の番号を決める。
    pub fn number_params(&mut self, saved: &[ParamKey]) {
        let port = |p: &PortInfo| Numbered { slot: p.index, name: p.symbol.to_string_lossy().into_owned(), wish: p.index };
        let prop = |(slot, p): (u32, &PropInfo)| Numbered { slot, name: p.uri.clone(), wish: property_id(&p.uri) };
        let props = (self.ports.len() as u32..).zip(&self.props).map(prop);
        let params: Vec<_> = self.ports.iter().filter(|p| p.is_param()).map(port).chain(props).collect();
        self.ids = ParamIds::new(&params, saved);
    }

    fn classify(&mut self, p: &PortInfo) {
        let i = p.index;
        match p.kind {
            PortKind::Audio if p.input && p.side_chain => {
                let same_group = |aux: &&mut Vec<u32>| self.ports[aux[0] as usize].group == p.group;
                match self.aux_in.iter_mut().find(same_group) {
                    Some(aux) => aux.push(i),
                    None => self.aux_in.push(vec![i]),
                }
            }
            PortKind::Audio if p.input => self.main_in.push(i),
            // 出力は、全部読んでから分ける ([`Self::split_outputs`])。
            PortKind::Audio => {}
            PortKind::Atom { midi, time, .. } if p.input => {
                if midi && self.midi_in.is_none() {
                    self.midi_in = Some(i);
                }
                self.has_time_input |= time;
            }
            PortKind::Atom { midi: true, .. } if self.midi_out.is_none() => self.midi_out = Some(i),
            PortKind::Control { .. } if p.input => {
                self.control_inputs.push(i);
                if p.designation == Designation::FreeWheeling {
                    self.freewheel_inputs.push(i);
                }
            }
            PortKind::Control { .. } => {
                self.control_outputs.push(i);
                if p.designation == Designation::Latency && self.latency_port.is_none() {
                    self.latency_port = Some(i);
                }
            }
            _ => {}
        }
    }

    /// `symbol` のポートの index (state の保存 / 復元と UI の `ui:portMap` — どちらも audio thread の外)。
    pub fn index_of_symbol(&self, symbol: &CStr) -> Option<u32> {
        self.ports.iter().find(|p| p.symbol.as_c_str() == symbol).map(|p| p.index)
    }

    /// 置き場 `port` の param の (min, max)。param でなければ `None`。
    pub fn param_range(&self, port: u32) -> Option<(f32, f32)> {
        if let Some(p) = self.prop(port) {
            return Some((p.min, p.max));
        }
        match self.ports.get(port as usize).filter(|p| p.is_param())?.kind {
            PortKind::Control { min, max, .. } => Some((min, max)),
            _ => None,
        }
    }

    /// プラグインの UI が書いてよいポート (param と `lv2:enabled`) の (min, max)。
    pub fn ui_range(&self, port: u32) -> Option<(f32, f32)> {
        let enabled = self.ports.get(port as usize)?.input && self.ports[port as usize].designation == Designation::Enabled;
        if enabled { Some((0.0, 1.0)) } else { self.param_range(port) }
    }

    /// atom ポートの容量の最大 (`buf-size:sequenceSize` の option と、UI ⇄ DSP の ring の大きさ)。
    pub fn max_atom_capacity(&self) -> usize {
        self.ports
            .iter()
            .filter_map(|p| match p.kind {
                PortKind::Atom { capacity, .. } => Some(capacity),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// daw_01 の port 構成 (capability の SSoT、`common::port_config`)。
    pub fn port_config(&self) -> common::port_config::PortConfig {
        common::port_config::PortConfig {
            has_note_input: self.midi_in.is_some(),
            has_note_output: self.midi_out.is_some(),
            has_audio_output: !self.main_out.is_empty(),
            has_audio_input: !self.main_in.is_empty(),
            has_video_input: false,
            has_video_output: false,
        }
    }

    /// param `id` の値の文字の作り方と、離散値か。
    pub fn value_text(&self, id: u32) -> Option<(&ValueText, bool)> {
        let slot = self.ids.port(id)?;
        let port = self.ports.get(slot as usize).map(|p| (&p.value_text, p.stepped));
        port.or_else(|| self.prop(slot).map(|p| (&p.value_text, p.stepped)))
    }

    /// param 一覧 (Par パネル / automation の口)。
    pub fn params(&self) -> Vec<PluginParamInfo> {
        self.ports
            .iter()
            .filter(|p| p.is_param())
            .filter_map(|p| {
                let PortKind::Control { min, max, default } = p.kind else {
                    return None;
                };
                let mut flags = 0;
                if p.stepped {
                    flags |= plugin_param_flags::STEPPED;
                }
                if !p.not_automatic {
                    flags |= plugin_param_flags::AUTOMATABLE;
                }
                if p.not_on_gui {
                    flags |= plugin_param_flags::HIDDEN;
                }
                Some(PluginParamInfo {
                    id: self.ids.of(p.index)?,
                    name: p.name.clone(),
                    module: String::new(),
                    min_value: f64::from(min),
                    max_value: f64::from(max),
                    default_value: f64::from(default),
                    flags,
                })
            })
            .chain(self.props.iter().filter_map(|p| Some(p.param(self.ids.of(*self.prop_slots.get(&p.urid)?)?))))
            .collect()
    }
}

/// `main` = `pg:mainInput` のグループ。ほかのグループの音声入力を副入力にする。ただし主な入力が 1 本だけで、次のグループも
/// 1 本だけなら、左右を別々のグループで名乗る物 (LSP の Phase Detector) と読み、その 1 本は main の右にする。
fn mark_side_chains(ports: &mut [PortInfo], main: Option<&str>) {
    let Some(main) = main else { return };
    let inputs = ports.iter().filter(|p| p.input && p.kind == PortKind::Audio && !p.side_chain);
    let groups: Vec<Option<String>> = inputs.map(|p| p.group.clone()).collect();
    let in_group = |group: &str| groups.iter().filter(|g| g.as_deref() == Some(group)).count();
    let mains = groups.iter().filter(|g| g.as_deref().is_none_or(|g| g == main)).count();
    let next = groups.iter().flatten().find(|g| *g != main);
    let right = next.filter(|next| mains == 1 && in_group(next) == 1);
    for p in ports {
        p.side_chain |= p.group.as_ref().is_some_and(|g| g != main && Some(g) != right);
    }
}

fn read_port(
    world: &Lv2World,
    plugin: *const LilvPlugin,
    port: *const LilvPort,
    index: u32,
    sample_rate: f64,
) -> Result<PortInfo> {
    let nodes = &world.nodes;
    let is_a = |class| unsafe { ffi::lilv_port_is_a(plugin, port, class) };
    let has = |prop| unsafe { ffi::lilv_port_has_property(plugin, port, prop) };
    let symbol_s = node_string(unsafe { ffi::lilv_port_get_symbol(plugin, port) });
    let symbol = CString::new(symbol_s.clone()).context("port symbol contains NUL")?;
    let name = OwnedNode::take_string_or(unsafe { ffi::lilv_port_get_name(plugin, port) }, &symbol_s);
    let input = is_a(nodes.input_port);
    anyhow::ensure!(input || is_a(nodes.output_port), "port {symbol_s} is neither input nor output");
    let sample_rate_relative = has(nodes.sample_rate);
    let designation = designation_of(world, plugin, port);

    let kind = if is_a(nodes.audio_port) {
        PortKind::Audio
    } else if is_a(nodes.control_port) {
        let (mut min, mut max, mut default) = range(plugin, port);
        if sample_rate_relative {
            #[allow(clippy::cast_possible_truncation)]
            let sr = sample_rate as f32;
            min *= sr;
            max *= sr;
            default *= sr;
        }
        if designation == Designation::Enabled {
            default = 1.0;
        }
        PortKind::Control { min, max, default }
    } else if is_a(nodes.cv_port) {
        PortKind::Cv
    } else if is_a(nodes.atom_port) {
        let supports = |ev| unsafe { ffi::lilv_port_supports_event(plugin, port, ev) };
        let min_size = OwnedNode::from_raw(unsafe { ffi::lilv_port_get(plugin, port, nodes.minimum_size) })
            .and_then(|n| node_f32(n.as_ptr()))
            .map_or(0, |v| v.max(0.0) as usize);
        PortKind::Atom {
            midi: supports(nodes.midi_event),
            time: supports(nodes.time_position),
            patch: supports(nodes.patch_message),
            capacity: min_size.max(DEFAULT_ATOM_CAPACITY),
        }
    } else if has(nodes.connection_optional) {
        PortKind::Unconnected
    } else {
        anyhow::bail!("port {symbol_s}: unsupported port type (not Audio / Control / CV / Atom)");
    };

    let group = OwnedNode::from_raw(unsafe { ffi::lilv_port_get(plugin, port, nodes.group) });
    let side_chain_of = OwnedNode::from_raw(unsafe { ffi::lilv_port_get(plugin, port, nodes.side_chain_of) });
    let in_side_chain = |g: &OwnedNode| !world.objects(g.as_ptr(), nodes.side_chain_of).is_empty();

    Ok(PortInfo {
        index,
        symbol,
        name,
        input,
        kind,
        designation,
        side_chain: has(nodes.is_side_chain) || side_chain_of.is_some() || group.as_ref().is_some_and(in_side_chain),
        group: group.map(|g| node_string(g.as_ptr())),
        stepped: has(nodes.integer) || has(nodes.toggled) || has(nodes.enumeration),
        sample_rate_relative,
        not_on_gui: has(nodes.not_on_gui),
        not_automatic: has(nodes.not_automatic),
        value_text: ValueText::read(world, unsafe { ffi::lilv_port_get_node(plugin, port) }),
    })
}

fn designation_of(world: &Lv2World, plugin: *const LilvPlugin, port: *const LilvPort) -> Designation {
    let nodes = &world.nodes;
    if unsafe { ffi::lilv_port_has_property(plugin, port, nodes.reports_latency) } {
        return Designation::Latency;
    }
    let Some(d) = OwnedNode::from_raw(unsafe { ffi::lilv_port_get(plugin, port, nodes.designation) }) else {
        return Designation::None;
    };
    let uri = node_string(d.as_ptr());
    let eq = |n| node_string(n) == uri;
    if eq(nodes.free_wheeling) {
        Designation::FreeWheeling
    } else if eq(nodes.enabled) {
        Designation::Enabled
    } else if eq(nodes.latency) {
        Designation::Latency
    } else {
        Designation::None
    }
}

/// ControlPort の (min, max, default)。欠けていれば 0..1 / min。default が範囲外なら範囲に収める。
fn range(plugin: *const LilvPlugin, port: *const LilvPort) -> (f32, f32, f32) {
    let mut def = std::ptr::null_mut();
    let mut min = std::ptr::null_mut();
    let mut max = std::ptr::null_mut();
    unsafe { ffi::lilv_port_get_range(plugin, port, &raw mut def, &raw mut min, &raw mut max) };
    let take = |n| OwnedNode::from_raw(n).and_then(|n| node_f32(n.as_ptr()));
    let (def, min, max) = (take(def), take(min), take(max));
    let lo = min.unwrap_or(0.0);
    let hi = max.unwrap_or(1.0).max(lo);
    (lo, hi, def.unwrap_or(lo).clamp(lo, hi))
}

/// プラグインの種別 (`rdf:type`) とポートから、DB の `features` (CLAP の feature 名に揃える) を作る。
/// `instrument` は `lv2:InstrumentPlugin` (または note 入力があって音声入力が無い)、それ以外で音声入力があれば
/// `audio-effect`、note だけを出すなら `note-effect`。
///
/// 種別は TTL を直接見る。`lilv_plugin_get_class` は、探索パスに仕様の bundle (`lv2core.lv2`) が無いと (NixOS の profile)
/// 全部を基底の `lv2:Plugin` と答える。
pub fn db_features(world: &Lv2World, plugin: *const LilvPlugin, layout: &PortLayout) -> Vec<String> {
    let types = world.objects(unsafe { ffi::lilv_plugin_get_uri(plugin) }, world.nodes.rdf_type);
    let instrument = types.contains(&node_string(world.nodes.instrument_plugin))
        || (layout.midi_in.is_some() && layout.main_in.is_empty() && !layout.main_out.is_empty());
    let kind = if instrument {
        "instrument"
    } else if !layout.main_in.is_empty() {
        "audio-effect"
    } else if layout.midi_out.is_some() {
        "note-effect"
    } else {
        "audio-effect"
    };
    vec![kind.to_string()]
}
