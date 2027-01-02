//! lilv の world (LV2 の RDF データ全体) と URID map。
//!
//! [`Lv2World`] はプロセスに 1 つ ([`crate::module_cache::ModuleCache`] が持つ)。lilv は thread-safe ではないので
//! world に触るのは plugin-main スレッドだけ (scan は使い捨てプロセスで自前の world を作る)。インスタンス
//! ([`super::plugin::Lv2Plugin`]) は `Arc` で world を握り、world は最後のインスタンスより後に畳まれる
//! (`LilvPlugin` / `LilvInstance` は world の中のデータを指す)。
//!
//! URID map (`urid.h`) は world と同じ寿命で 1 つ。LV2 の URID はインスタンスの寿命の間ずっと同じ値を返す
//! 契約で、プラグインは任意のスレッドから呼べる (`urid.h`: 「not necessarily very fast or RT-safe」) ので Mutex で守る
//! (jalv の `symap_lock` と同じ)。

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use lv2_sys::{LV2_URID, LV2_URID_Map, LV2_URID_Unmap};

use super::ffi::{self, LilvNode, LilvNodes, LilvPlugin, LilvWorld};

/// lilv の world と、このホストが使う URI の node / URID。
pub struct Lv2World {
    pub nodes: Nodes,
    pub urids: Urids,
    urid: Box<UridMapper>,
    /// **最後に宣言** = 最後に落ちる (node の free は world が要る)。
    world: WorldPtr,
}

// SAFETY: lilv の world に触るのは plugin-main スレッドだけ (module doc)。`Arc` で instance が持ち回すために
// Send / Sync を名乗るが、別スレッドから lilv を呼ぶ経路は無い。URID map は Mutex で守る。
unsafe impl Send for Lv2World {}
unsafe impl Sync for Lv2World {}

struct WorldPtr(*mut LilvWorld);

impl Drop for WorldPtr {
    fn drop(&mut self) {
        unsafe { ffi::lilv_world_free(self.0) };
    }
}

impl Lv2World {
    /// world を作り、`LV2_PATH` (無ければ lilv の既定 + nix の profile — `crate::plugin_paths`) の bundle を全部読む。
    /// プラグイン本体の `.ttl` は使うときに lilv が読む (manifest だけ先に読む)。
    pub fn load_all() -> Result<Self> {
        let raw = unsafe { ffi::lilv_world_new() };
        anyhow::ensure!(!raw.is_null(), "lilv_world_new failed");
        let world = WorldPtr(raw);
        // `LV2_PATH` が無ければ、lilv の既定に nix の profile を足した探索パスを渡す (`plugin_paths::lv2_search_path`)。
        if let Some(path) = crate::plugin_paths::lv2_search_path() {
            tracing::info!(lv2_path = %path.to_string_lossy(), "LV2 search path");
            let c = CString::new(path.into_encoded_bytes()).context("LV2 search path contains NUL")?;
            let node = OwnedNode::from_raw(unsafe { ffi::lilv_new_string(raw, c.as_ptr()) }).context("lilv_new_string failed")?;
            unsafe { ffi::lilv_world_set_option(raw, ffi::LILV_OPTION_LV2_PATH.as_ptr(), node.as_ptr()) };
        }
        unsafe { ffi::lilv_world_load_all(raw) };
        Ok(Self::new(world))
    }

    fn new(world: WorldPtr) -> Self {
        let urid = UridMapper::new();
        Self { nodes: Nodes::new(world.0), urids: Urids::new(&urid), urid, world }
    }

    /// `bundle` だけを読んだ world (この機械の LV2 も、仕様の bundle も読まない)。
    #[cfg(test)]
    pub(super) fn of_bundle(bundle: &Path) -> Self {
        let this = Self::new(WorldPtr(unsafe { ffi::lilv_world_new() }));
        let node = this.new_dir_uri(bundle).unwrap();
        unsafe { ffi::lilv_world_load_bundle(this.raw(), node.as_ptr()) };
        this
    }

    pub fn raw(&self) -> *mut LilvWorld {
        self.world.0
    }

    pub fn urid(&self) -> &UridMapper {
        &self.urid
    }

    /// 全プラグイン (lilv の collection は world が持つ)。
    pub fn all_plugins(&self) -> Vec<*const LilvPlugin> {
        let plugins = unsafe { ffi::lilv_world_get_all_plugins(self.raw()) };
        unsafe {
            ffi::collect(plugins, ffi::lilv_plugins_begin, ffi::lilv_plugins_is_end, ffi::lilv_plugins_get, ffi::lilv_plugins_next)
        }
    }

    /// URI でプラグインを引く。world を作った後に入れた bundle は manifest をまだ読んでいないので、見つからなければ
    /// `bundle` (DB に記録した `.lv2` ディレクトリ) を読んで引き直す。
    pub fn find_plugin(&self, uri: &str, bundle: &Path) -> Result<*const LilvPlugin> {
        if let Some(p) = self.plugin_by_uri(uri)? {
            return Ok(p);
        }
        let bundle_node = self.new_dir_uri(bundle)?;
        unsafe { ffi::lilv_world_load_bundle(self.raw(), bundle_node.as_ptr()) };
        self.plugin_by_uri(uri)?
            .with_context(|| format!("LV2 plugin {uri} not found (bundle {})", bundle.display()))
    }

    pub fn new_uri(&self, uri: &str) -> Result<OwnedNode> {
        let c = CString::new(uri).context("URI contains NUL")?;
        OwnedNode::from_raw(unsafe { ffi::lilv_new_uri(self.raw(), c.as_ptr()) })
            .with_context(|| format!("lilv_new_uri failed for {uri}"))
    }

    fn plugin_by_uri(&self, uri: &str) -> Result<Option<*const LilvPlugin>> {
        let node = self.new_uri(uri)?;
        let plugins = unsafe { ffi::lilv_world_get_all_plugins(self.raw()) };
        let p = unsafe { ffi::lilv_plugins_get_by_uri(plugins, node.as_ptr()) };
        Ok((!p.is_null()).then_some(p))
    }

    /// ディレクトリ (bundle) の file URI ([`dir_with_slash`] — lilv.h `lilv_world_load_bundle`: 「bundle_uri must be
    /// a fully qualified URI to the bundle directory, with the trailing slash」。`/` が無いと bundle の中の
    /// `manifest.ttl` / `<plugin>.ttl` を親ディレクトリの中で探してしまう)。
    fn new_dir_uri(&self, dir: &Path) -> Result<OwnedNode> {
        let c = CString::new(dir_with_slash(dir)).context("path contains NUL")?;
        OwnedNode::from_raw(unsafe { ffi::lilv_new_file_uri(self.raw(), std::ptr::null(), c.as_ptr()) })
            .with_context(|| format!("lilv_new_file_uri failed for {}", dir.display()))
    }

    /// `<subject> <predicate> ?o` の ?o を文字列で (`lilv_world_find_nodes`)。
    pub fn objects(&self, subject: *const LilvNode, predicate: *const LilvNode) -> Vec<String> {
        take_node_strings(unsafe { ffi::lilv_world_find_nodes(self.raw(), subject, predicate, std::ptr::null()) })
    }

    /// `<subject> <predicate> ?o` の ?o ごとに `f` を呼ぶ。node は `f` の間だけ有効。
    pub fn for_each_object(&self, subject: *const LilvNode, predicate: *const LilvNode, mut f: impl FnMut(*const LilvNode)) {
        let nodes = unsafe { ffi::lilv_world_find_nodes(self.raw(), subject, predicate, std::ptr::null()) };
        if nodes.is_null() {
            return;
        }
        let all = unsafe {
            ffi::collect(nodes.cast_const(), ffi::lilv_nodes_begin, ffi::lilv_nodes_is_end, ffi::lilv_nodes_get, ffi::lilv_nodes_next)
        };
        all.into_iter().for_each(&mut f);
        unsafe { ffi::lilv_nodes_free(nodes) };
    }

    /// `<plugin> <predicate> ?o` の ?o ごとに、その `rdfs:seeAlso` の先を読み足す。lilv が自分で読むのはプラグインの分だけ
    /// (UI の分は頼まれるまで読まない)。
    ///
    /// 読んだものは戻さない (`lilv_world_unload_resource`): 同じファイルをプラグインも指していると、そちらの記述まで消える。
    pub fn load_resources(&self, plugin: *const LilvPlugin, predicate: *const LilvNode) {
        // プラグイン自身の記述がまだなら、これが読む (`lilv_world_find_nodes` は読まない)。
        let nodes = unsafe { ffi::lilv_plugin_get_value(plugin, predicate) };
        if nodes.is_null() {
            return;
        }
        let all = unsafe {
            ffi::collect(nodes.cast_const(), ffi::lilv_nodes_begin, ffi::lilv_nodes_is_end, ffi::lilv_nodes_get, ffi::lilv_nodes_next)
        };
        for n in all {
            if unsafe { ffi::lilv_world_load_resource(self.raw(), n) } < 0 {
                tracing::warn!(resource = %node_string(n), "LV2: rdfs:seeAlso の先を読めない");
            }
        }
        unsafe { ffi::lilv_nodes_free(nodes) };
    }

    /// プラグインの名前 (`doap:name`)。無ければ `fallback` (URI)。
    pub fn plugin_name(plugin: *const LilvPlugin, fallback: &str) -> String {
        OwnedNode::take_string_or(unsafe { ffi::lilv_plugin_get_name(plugin) }, fallback)
    }
}

/// ディレクトリのパスを末尾 `/` 付きの byte 列で (LV2 の bundle のパスの作法 — lv2.h `instantiate` / ui.h
/// `instantiate` の `bundle_path` も「MUST include the trailing directory separator」)。
pub fn dir_with_slash(dir: &Path) -> Vec<u8> {
    let mut bytes = dir.as_os_str().as_encoded_bytes().to_vec();
    if bytes.last() != Some(&b'/') {
        bytes.push(b'/');
    }
    bytes
}

/// `lilv_new_*` / `lilv_*_get_name` 等が返す「呼び側が free する」node (drop で `lilv_node_free`)。
pub struct OwnedNode(*mut LilvNode);

impl OwnedNode {
    /// null なら `None`。
    pub fn from_raw(n: *mut LilvNode) -> Option<Self> {
        (!n.is_null()).then_some(Self(n))
    }

    /// `uri` は NUL 終端 (`lv2_sys` の URI 定数)。
    fn uri(world: *mut LilvWorld, uri: &[u8]) -> Self {
        debug_assert_eq!(uri.last(), Some(&0));
        Self(unsafe { ffi::lilv_new_uri(world, uri.as_ptr().cast::<c_char>()) })
    }

    pub fn as_ptr(&self) -> *const LilvNode {
        self.0
    }

    /// 文字列にして手放す。null なら `fallback`。
    pub fn take_string_or(n: *mut LilvNode, fallback: &str) -> String {
        Self::from_raw(n).map_or_else(|| fallback.to_string(), |n| node_string(n.as_ptr()))
    }
}

impl Drop for OwnedNode {
    fn drop(&mut self) {
        unsafe { ffi::lilv_node_free(self.0) };
    }
}

/// lilv の node の文字列 (`lilv_node_as_string`)。null / 非 UTF-8 は lossy。
pub fn node_string(n: *const LilvNode) -> String {
    let s = if n.is_null() { std::ptr::null() } else { unsafe { ffi::lilv_node_as_string(n) } };
    if s.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

/// lilv の node の数値 (float / int / bool のどれでも)。数値でなければ `None`。
pub fn node_f32(n: *const LilvNode) -> Option<f32> {
    if n.is_null() {
        return None;
    }
    unsafe {
        if ffi::lilv_node_is_float(n) {
            Some(ffi::lilv_node_as_float(n))
        } else if ffi::lilv_node_is_int(n) {
            #[allow(clippy::cast_precision_loss)]
            Some(ffi::lilv_node_as_int(n) as f32)
        } else if ffi::lilv_node_is_bool(n) {
            Some(if ffi::lilv_node_as_bool(n) { 1.0 } else { 0.0 })
        } else {
            None
        }
    }
}

/// file URI の node (`file:///...`) をローカルのパスに (`lilv_node_get_path`)。
pub fn node_path(n: *const LilvNode) -> Option<std::path::PathBuf> {
    if n.is_null() {
        return None;
    }
    let p = unsafe { ffi::lilv_node_get_path(n, std::ptr::null_mut()) };
    if p.is_null() {
        return None;
    }
    let path = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { ffi::lilv_free(p.cast()) };
    Some(std::path::PathBuf::from(path))
}

/// 「呼び側が free する」node の集合を文字列にして手放す (null は空)。
pub fn take_node_strings(nodes: *mut LilvNodes) -> Vec<String> {
    let items = unsafe {
        ffi::collect(nodes.cast_const(), ffi::lilv_nodes_begin, ffi::lilv_nodes_is_end, ffi::lilv_nodes_get, ffi::lilv_nodes_next)
    };
    let out = items.into_iter().map(node_string).collect();
    if !nodes.is_null() {
        unsafe { ffi::lilv_nodes_free(nodes) };
    }
    out
}

/// このホストが問い合わせに使う URI の node。1 か所 (この macro の呼び出し) に並べ、world と同じ寿命で持つ
/// (`OwnedNode` の drop で free — [`Lv2World`] の world より先に落ちる)。
macro_rules! nodes {
    ($($name:ident = $uri:expr,)*) => {
        pub struct Nodes {
            $(pub $name: *const LilvNode,)*
            _owned: Vec<OwnedNode>,
        }

        impl Nodes {
            fn new(world: *mut LilvWorld) -> Self {
                let mut owned = Vec::new();
                let mut make = |uri: &[u8]| {
                    let n = OwnedNode::uri(world, uri);
                    let p = n.as_ptr();
                    owned.push(n);
                    p
                };
                $(let $name = make($uri);)*
                Self { $($name,)* _owned: owned }
            }
        }
    };
}

nodes! {
    audio_port = lv2_sys::LV2_CORE__AudioPort,
    control_port = lv2_sys::LV2_CORE__ControlPort,
    cv_port = lv2_sys::LV2_CORE__CVPort,
    atom_port = lv2_sys::LV2_ATOM__AtomPort,
    input_port = lv2_sys::LV2_CORE__InputPort,
    output_port = lv2_sys::LV2_CORE__OutputPort,
    connection_optional = lv2_sys::LV2_CORE__connectionOptional,
    integer = lv2_sys::LV2_CORE__integer,
    toggled = lv2_sys::LV2_CORE__toggled,
    enumeration = lv2_sys::LV2_CORE__enumeration,
    sample_rate = lv2_sys::LV2_CORE__sampleRate,
    reports_latency = lv2_sys::LV2_CORE__reportsLatency,
    is_side_chain = LV2_CORE_IS_SIDE_CHAIN,
    not_on_gui = lv2_sys::LV2_PORT_PROPS__notOnGUI,
    not_automatic = lv2_sys::LV2_PORT_PROPS__notAutomatic,
    designation = lv2_sys::LV2_CORE__designation,
    free_wheeling = lv2_sys::LV2_CORE__freeWheeling,
    enabled = LV2_CORE_ENABLED,
    latency = lv2_sys::LV2_CORE__latency,
    midi_event = lv2_sys::LV2_MIDI__MidiEvent,
    time_position = lv2_sys::LV2_TIME__Position,
    minimum_size = lv2_sys::LV2_RESIZE_PORT__minimumSize,
    group = lv2_sys::LV2_PORT_GROUPS__group,
    scale_point = lv2_sys::LV2_CORE__scalePoint,
    rdf_value = RDF_VALUE,
    rdfs_label = RDFS_LABEL,
    unit = lv2_sys::LV2_UNITS__unit,
    unit_symbol = lv2_sys::LV2_UNITS__symbol,
    main_input = lv2_sys::LV2_PORT_GROUPS__mainInput,
    main_output = lv2_sys::LV2_PORT_GROUPS__mainOutput,
    side_chain_of = lv2_sys::LV2_PORT_GROUPS__sideChainOf,
    instrument_plugin = lv2_sys::LV2_CORE__InstrumentPlugin,
    ui = lv2_sys::LV2_UI__ui,
    x11_ui = lv2_sys::LV2_UI__X11UI,
    worker_schedule = lv2_sys::LV2_WORKER__schedule,
    worker_interface = lv2_sys::LV2_WORKER__interface,
    required_feature = lv2_sys::LV2_CORE__requiredFeature,
    optional_feature = lv2_sys::LV2_CORE__optionalFeature,
    load_default_state = lv2_sys::LV2_STATE__loadDefaultState,
    patch_writable = PATCH_WRITABLE,
    patch_message = lv2_sys::LV2_PATCH__Message,
    rdfs_range = RDFS_RANGE,
    minimum = lv2_sys::LV2_CORE__minimum,
    maximum = lv2_sys::LV2_CORE__maximum,
    default = lv2_sys::LV2_CORE__default,
    port_property = lv2_sys::LV2_CORE__portProperty,
    control = lv2_sys::LV2_CORE__control,
    doap_name = DOAP_NAME,
    rdf_type = RDF_TYPE,
    preset = lv2_sys::LV2_PRESETS__Preset,
    preset_bank = lv2_sys::LV2_PRESETS__bank,
}

/// `lv2:isSideChain` / `lv2:enabled` は LV2 1.18.0 (`lv2-sys` の版) の header に無い (1.18.10 の `lv2core.ttl` /
/// `lv2.h` にはある)。
const LV2_CORE_IS_SIDE_CHAIN: &[u8] = b"http://lv2plug.in/ns/lv2core#isSideChain\0";
const LV2_CORE_ENABLED: &[u8] = b"http://lv2plug.in/ns/lv2core#enabled\0";
/// lilv.h `LILV_NS_DOAP` + `name` (project の名前。`lilv_plugin_get_project` が返すのは project の URI —
/// lilv.h: 「More information about the project can be read via lilv_world_find_nodes(), typically using properties
/// from DOAP (such as doap:name)」)。
const DOAP_NAME: &[u8] = b"http://usefulinc.com/ns/doap#name\0";
const RDFS_RANGE: &[u8] = b"http://www.w3.org/2000/01/rdf-schema#range\0";
/// `lv2-sys` の版の header に無い。
const PATCH_WRITABLE: &[u8] = b"http://lv2plug.in/ns/ext/patch#writable\0";
const PATCH_PROPERTY: &[u8] = b"http://lv2plug.in/ns/ext/patch#property\0";
const RDF_VALUE: &[u8] = b"http://www.w3.org/1999/02/22-rdf-syntax-ns#value\0";
const RDFS_LABEL: &[u8] = b"http://www.w3.org/2000/01/rdf-schema#label\0";
const RDF_TYPE: &[u8] = b"http://www.w3.org/1999/02/22-rdf-syntax-ns#type\0";

/// world 全体で使う URID (map は world と同じ寿命で値が変わらないので、1 度だけ map して配る)。
#[derive(Clone, Copy)]
pub struct Urids {
    pub atom_float: LV2_URID,
    pub atom_double: LV2_URID,
    pub atom_int: LV2_URID,
    pub atom_long: LV2_URID,
    pub atom_bool: LV2_URID,
    pub atom_sequence: LV2_URID,
    pub atom_chunk: LV2_URID,
    pub atom_object: LV2_URID,
    pub event_transfer: LV2_URID,
    pub midi_event: LV2_URID,
    pub state_changed: LV2_URID,
    pub atom_urid: LV2_URID,
    pub atom_string: LV2_URID,
    pub patch_set: LV2_URID,
    pub patch_get: LV2_URID,
    pub patch_put: LV2_URID,
    pub patch_property: LV2_URID,
    pub patch_value: LV2_URID,
    pub patch_body: LV2_URID,
}

impl Urids {
    pub(super) fn new(m: &UridMapper) -> Self {
        Self {
            atom_float: m.map_bytes(lv2_sys::LV2_ATOM__Float),
            atom_double: m.map_bytes(lv2_sys::LV2_ATOM__Double),
            atom_int: m.map_bytes(lv2_sys::LV2_ATOM__Int),
            atom_long: m.map_bytes(lv2_sys::LV2_ATOM__Long),
            atom_bool: m.map_bytes(lv2_sys::LV2_ATOM__Bool),
            atom_sequence: m.map_bytes(lv2_sys::LV2_ATOM__Sequence),
            atom_chunk: m.map_bytes(lv2_sys::LV2_ATOM__Chunk),
            atom_object: m.map_bytes(lv2_sys::LV2_ATOM__Object),
            event_transfer: m.map_bytes(lv2_sys::LV2_ATOM__eventTransfer),
            midi_event: m.map_bytes(lv2_sys::LV2_MIDI__MidiEvent),
            state_changed: m.map_bytes(lv2_sys::LV2_STATE__StateChanged),
            atom_urid: m.map_bytes(lv2_sys::LV2_ATOM__URID),
            atom_string: m.map_bytes(lv2_sys::LV2_ATOM__String),
            patch_set: m.map_bytes(lv2_sys::LV2_PATCH__Set),
            patch_get: m.map_bytes(lv2_sys::LV2_PATCH__Get),
            patch_put: m.map_bytes(lv2_sys::LV2_PATCH__Put),
            patch_property: m.map_bytes(PATCH_PROPERTY),
            patch_value: m.map_bytes(lv2_sys::LV2_PATCH__value),
            patch_body: m.map_bytes(lv2_sys::LV2_PATCH__body),
        }
    }

    /// 整数だけを取る atom の型 (Int / Long / Bool)。
    pub fn is_whole(&self, ty: LV2_URID) -> bool {
        [self.atom_int, self.atom_long, self.atom_bool].contains(&ty)
    }

    pub fn is_number(&self, ty: LV2_URID) -> bool {
        self.is_whole(ty) || [self.atom_float, self.atom_double].contains(&ty)
    }

    /// 数値の atom (型と本体) の値。数値でない・短すぎる・有限でなければ `None`。
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn number(&self, ty: LV2_URID, body: &[u8]) -> Option<f32> {
        let four = || body.first_chunk::<4>().copied();
        let eight = || body.first_chunk::<8>().copied();
        let value = match ty {
            t if t == self.atom_float => f32::from_ne_bytes(four()?),
            t if t == self.atom_double => f64::from_ne_bytes(eight()?) as f32,
            t if t == self.atom_int || t == self.atom_bool => i32::from_ne_bytes(four()?) as f32,
            t if t == self.atom_long => i64::from_ne_bytes(eight()?) as f32,
            _ => return None,
        };
        value.is_finite().then_some(value)
    }
}

// ====================================================================
// URID map
// ====================================================================

#[derive(Default)]
struct UridTable {
    by_uri: HashMap<CString, LV2_URID>,
    /// `uris[urid - 1]`。`CString` の中身は別の heap にあり Vec が伸びても動かないので、unmap が返すポインタは
    /// 表が生きている間ずっと有効 (`urid.h`: 「A non-NULL return for a given urid will always be the same」)。
    uris: Vec<CString>,
}

/// `urid:map` / `urid:unmap` の実体。`Box` に入れてアドレスを固定する (feature の handle が自分を指す)。
pub struct UridMapper {
    table: Mutex<UridTable>,
    map: LV2_URID_Map,
    unmap: LV2_URID_Unmap,
}

// SAFETY: 表は Mutex で守る。`map` / `unmap` の handle は自分自身を指すだけ。
unsafe impl Send for UridMapper {}
unsafe impl Sync for UridMapper {}

impl UridMapper {
    pub(super) fn new() -> Box<Self> {
        let mut b = Box::new(Self {
            table: Mutex::new(UridTable::default()),
            map: LV2_URID_Map { handle: std::ptr::null_mut(), map: Some(urid_map) },
            unmap: LV2_URID_Unmap { handle: std::ptr::null_mut(), unmap: Some(urid_unmap) },
        });
        let me = std::ptr::from_mut::<Self>(&mut b).cast::<c_void>();
        b.map.handle = me;
        b.unmap.handle = me;
        b
    }

    /// URI → URID (無ければ振る)。0 は返さない。
    pub fn map(&self, uri: &CStr) -> LV2_URID {
        let mut t = self.table.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(&id) = t.by_uri.get(uri) {
            return id;
        }
        t.uris.push(uri.to_owned());
        let id = LV2_URID::try_from(t.uris.len()).unwrap_or(0);
        t.by_uri.insert(uri.to_owned(), id);
        id
    }

    /// いままでに振った URID の全部。
    pub fn known(&self) -> std::ops::RangeInclusive<LV2_URID> {
        let t = self.table.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        1..=LV2_URID::try_from(t.uris.len()).unwrap_or(LV2_URID::MAX)
    }

    /// `lv2_sys` の URI 定数 (NUL 終端の byte 列) を map する。
    pub fn map_bytes(&self, uri: &[u8]) -> LV2_URID {
        CStr::from_bytes_with_nul(uri).map_or(0, |c| self.map(c))
    }

    fn unmap(&self, id: LV2_URID) -> *const c_char {
        let t = self.table.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(i) = (id as usize).checked_sub(1) else {
            return std::ptr::null();
        };
        t.uris.get(i).map_or(std::ptr::null(), |s| s.as_ptr())
    }

    /// `urid:map` の feature data (lilv の state にも渡す)。
    pub fn map_ptr(&self) -> *mut LV2_URID_Map {
        std::ptr::from_ref(&self.map).cast_mut()
    }

    pub fn unmap_ptr(&self) -> *mut LV2_URID_Unmap {
        std::ptr::from_ref(&self.unmap).cast_mut()
    }
}

unsafe extern "C" fn urid_map(handle: *mut c_void, uri: *const c_char) -> LV2_URID {
    if handle.is_null() || uri.is_null() {
        return 0;
    }
    let me = unsafe { &*handle.cast::<UridMapper>() };
    me.map(unsafe { CStr::from_ptr(uri) })
}

unsafe extern "C" fn urid_unmap(handle: *mut c_void, id: LV2_URID) -> *const c_char {
    if handle.is_null() {
        return std::ptr::null();
    }
    let me = unsafe { &*handle.cast::<UridMapper>() };
    me.unmap(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urid_map_is_stable_and_unmaps_back() {
        let m = UridMapper::new();
        let a = m.map(c"http://example.org/a");
        let b = m.map(c"http://example.org/b");
        assert_ne!(a, 0);
        assert_ne!(a, b);
        assert_eq!(m.map(c"http://example.org/a"), a);
        // プラグインが呼ぶ C の口でも同じ値。unmap は同じ URI を返し、振っていない id は NULL。
        let via_c = unsafe { urid_map(m.map.handle, c"http://example.org/a".as_ptr()) };
        assert_eq!(via_c, a);
        let back = unsafe { urid_unmap(m.unmap.handle, b) };
        assert_eq!(unsafe { CStr::from_ptr(back) }, c"http://example.org/b");
        assert!(unsafe { urid_unmap(m.unmap.handle, 0) }.is_null());
        assert!(unsafe { urid_unmap(m.unmap.handle, 999) }.is_null());
    }
}
