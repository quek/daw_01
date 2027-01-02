//! lilv (0.24 以降) の C API のうち、このホストが使う関数だけの宣言。
//!
//! 一次情報: lilv 0.28.0 の `include/lilv-0/lilv/lilv.h` (nixpkgs `lilv.dev`)。宣言の形はそこから写す。
//! LV2 の型 (`LV2_Feature` / `LV2_URID_Map` 等) は `lv2-sys` のものを使う (lilv も同じ LV2 header を include する)。
//! リンクは build.rs (pkg-config の `lilv-0`)。
//!
//! lilv は thread-safe ではない: world とそこから得たものは **plugin-main スレッド** (と scan の使い捨てプロセス)
//! でだけ触る。`LilvInstance` の中身 (descriptor / handle) は LV2 の threading class に従って audio thread からも呼ぶ。

#![allow(non_camel_case_types)]

use std::ffi::{CStr, c_char, c_int, c_void};

use lv2_sys::{LV2_Descriptor, LV2_Feature, LV2_Handle, LV2_URID_Map, LV2_URID_Unmap};

/// lilv の不透明な型 (`typedef struct ...Impl ...` / `typedef void ...`)。
macro_rules! opaque {
    ($($name:ident),* $(,)?) => {
        $(
            #[repr(C)]
            pub struct $name {
                _private: [u8; 0],
            }
        )*
    };
}

opaque!(LilvWorld, LilvPlugin, LilvPort, LilvNode, LilvState, LilvUI, LilvIter, LilvPlugins, LilvNodes, LilvUIs);

/// `struct LilvInstanceImpl` (lilv.h: 公開の inline 関数が中身を直接読むので形は ABI の一部)。
#[repr(C)]
pub struct LilvInstance {
    pub lv2_descriptor: *const LV2_Descriptor,
    pub lv2_handle: LV2_Handle,
    pub pimpl: *mut c_void,
}

/// lilv の collection (`lilv_*_begin` / `_is_end` / `_get` / `_next` の 4 つ組) の要素を全部。
///
/// # Safety
/// `c` は lilv が返した有効な collection (null は空として扱う)。4 つの関数はその collection の型のもの。
pub unsafe fn collect<C, T>(
    c: *const C,
    begin: unsafe extern "C" fn(*const C) -> *mut LilvIter,
    is_end: unsafe extern "C" fn(*const C, *const LilvIter) -> bool,
    get: unsafe extern "C" fn(*const C, *const LilvIter) -> *const T,
    next: unsafe extern "C" fn(*const C, *mut LilvIter) -> *mut LilvIter,
) -> Vec<*const T> {
    let mut out = Vec::new();
    if c.is_null() {
        return out;
    }
    unsafe {
        let mut it = begin(c);
        while !is_end(c, it) {
            out.push(get(c, it));
            it = next(c, it);
        }
    }
    out
}

/// lilv.h `LILV_OPTION_LV2_PATH`。
pub const LILV_OPTION_LV2_PATH: &CStr = c"http://drobilla.net/ns/lilv#lv2-path";

/// `LilvGetPortValueFunc` — state の保存がポートの値を聞く。
pub type LilvGetPortValueFunc = unsafe extern "C" fn(
    port_symbol: *const c_char,
    user_data: *mut c_void,
    size: *mut u32,
    type_: *mut u32,
) -> *const c_void;

/// `LilvSetPortValueFunc` — state の復元がポートの値を渡す。
pub type LilvSetPortValueFunc = unsafe extern "C" fn(
    port_symbol: *const c_char,
    user_data: *mut c_void,
    value: *const c_void,
    size: u32,
    type_: u32,
);

/// `LilvUISupportedFunc` — UI の型をホストが埋め込めるか (0 = 不可、大きいほど良い)。
pub type LilvUISupportedFunc =
    unsafe extern "C" fn(container_type_uri: *const c_char, ui_type_uri: *const c_char) -> u32;

unsafe extern "C" {
    // --- world -------------------------------------------------------------------------------
    pub fn lilv_world_new() -> *mut LilvWorld;
    pub fn lilv_world_free(world: *mut LilvWorld);
    pub fn lilv_world_set_option(world: *mut LilvWorld, uri: *const c_char, value: *const LilvNode);
    pub fn lilv_world_load_all(world: *mut LilvWorld);
    pub fn lilv_world_load_bundle(world: *mut LilvWorld, bundle_uri: *const LilvNode);
    /// `rdfs:seeAlso` の先を読む。戻り値 = 読んだファイルの数 (-1 = 失敗)。
    pub fn lilv_world_load_resource(world: *mut LilvWorld, resource: *const LilvNode) -> c_int;
    pub fn lilv_world_get_all_plugins(world: *const LilvWorld) -> *const LilvPlugins;
    pub fn lilv_world_find_nodes(
        world: *mut LilvWorld,
        subject: *const LilvNode,
        predicate: *const LilvNode,
        object: *const LilvNode,
    ) -> *mut LilvNodes;

    // --- node --------------------------------------------------------------------------------
    pub fn lilv_new_uri(world: *mut LilvWorld, uri: *const c_char) -> *mut LilvNode;
    pub fn lilv_new_file_uri(world: *mut LilvWorld, host: *const c_char, path: *const c_char) -> *mut LilvNode;
    pub fn lilv_new_string(world: *mut LilvWorld, s: *const c_char) -> *mut LilvNode;
    pub fn lilv_node_free(val: *mut LilvNode);
    pub fn lilv_node_as_string(value: *const LilvNode) -> *const c_char;
    pub fn lilv_node_is_float(value: *const LilvNode) -> bool;
    pub fn lilv_node_is_int(value: *const LilvNode) -> bool;
    pub fn lilv_node_is_bool(value: *const LilvNode) -> bool;
    pub fn lilv_node_as_float(value: *const LilvNode) -> f32;
    pub fn lilv_node_as_int(value: *const LilvNode) -> i32;
    pub fn lilv_node_as_bool(value: *const LilvNode) -> bool;
    pub fn lilv_node_get_path(value: *const LilvNode, hostname: *mut *mut c_char) -> *mut c_char;
    pub fn lilv_free(ptr: *mut c_void);

    // --- collections -------------------------------------------------------------------------
    pub fn lilv_plugins_begin(collection: *const LilvPlugins) -> *mut LilvIter;
    pub fn lilv_plugins_next(collection: *const LilvPlugins, i: *mut LilvIter) -> *mut LilvIter;
    pub fn lilv_plugins_is_end(collection: *const LilvPlugins, i: *const LilvIter) -> bool;
    pub fn lilv_plugins_get(collection: *const LilvPlugins, i: *const LilvIter) -> *const LilvPlugin;
    pub fn lilv_plugins_get_by_uri(plugins: *const LilvPlugins, uri: *const LilvNode) -> *const LilvPlugin;

    pub fn lilv_nodes_begin(collection: *const LilvNodes) -> *mut LilvIter;
    pub fn lilv_nodes_next(collection: *const LilvNodes, i: *mut LilvIter) -> *mut LilvIter;
    pub fn lilv_nodes_is_end(collection: *const LilvNodes, i: *const LilvIter) -> bool;
    pub fn lilv_nodes_get(collection: *const LilvNodes, i: *const LilvIter) -> *const LilvNode;
    pub fn lilv_nodes_free(collection: *mut LilvNodes);

    pub fn lilv_uis_begin(collection: *const LilvUIs) -> *mut LilvIter;
    pub fn lilv_uis_next(collection: *const LilvUIs, i: *mut LilvIter) -> *mut LilvIter;
    pub fn lilv_uis_is_end(collection: *const LilvUIs, i: *const LilvIter) -> bool;
    pub fn lilv_uis_get(collection: *const LilvUIs, i: *const LilvIter) -> *const LilvUI;
    pub fn lilv_uis_free(collection: *mut LilvUIs);

    // --- plugin ------------------------------------------------------------------------------
    pub fn lilv_plugin_get_uri(plugin: *const LilvPlugin) -> *const LilvNode;
    pub fn lilv_plugin_get_value(plugin: *const LilvPlugin, predicate: *const LilvNode) -> *mut LilvNodes;
    pub fn lilv_plugin_get_name(plugin: *const LilvPlugin) -> *mut LilvNode;
    pub fn lilv_plugin_get_author_name(plugin: *const LilvPlugin) -> *mut LilvNode;
    pub fn lilv_plugin_get_project(plugin: *const LilvPlugin) -> *mut LilvNode;
    pub fn lilv_plugin_get_bundle_uri(plugin: *const LilvPlugin) -> *const LilvNode;
    /// `<related> lv2:appliesTo <plugin>` の subject のうち、`type` の物。
    pub fn lilv_plugin_get_related(plugin: *const LilvPlugin, type_: *const LilvNode) -> *mut LilvNodes;
    pub fn lilv_plugin_get_num_ports(plugin: *const LilvPlugin) -> u32;
    pub fn lilv_plugin_get_port_by_index(plugin: *const LilvPlugin, index: u32) -> *const LilvPort;
    pub fn lilv_plugin_get_required_features(plugin: *const LilvPlugin) -> *mut LilvNodes;
    pub fn lilv_plugin_has_feature(plugin: *const LilvPlugin, feature: *const LilvNode) -> bool;
    pub fn lilv_plugin_has_extension_data(plugin: *const LilvPlugin, uri: *const LilvNode) -> bool;
    pub fn lilv_plugin_get_uis(plugin: *const LilvPlugin) -> *mut LilvUIs;
    pub fn lilv_plugin_instantiate(
        plugin: *const LilvPlugin,
        sample_rate: f64,
        features: *const *const LV2_Feature,
    ) -> *mut LilvInstance;
    pub fn lilv_instance_free(instance: *mut LilvInstance);

    // --- port --------------------------------------------------------------------------------
    pub fn lilv_port_get_symbol(plugin: *const LilvPlugin, port: *const LilvPort) -> *const LilvNode;
    pub fn lilv_port_get_node(plugin: *const LilvPlugin, port: *const LilvPort) -> *const LilvNode;
    pub fn lilv_port_get_name(plugin: *const LilvPlugin, port: *const LilvPort) -> *mut LilvNode;
    pub fn lilv_port_get_range(
        plugin: *const LilvPlugin,
        port: *const LilvPort,
        def: *mut *mut LilvNode,
        min: *mut *mut LilvNode,
        max: *mut *mut LilvNode,
    );
    pub fn lilv_port_is_a(plugin: *const LilvPlugin, port: *const LilvPort, port_class: *const LilvNode) -> bool;
    pub fn lilv_port_has_property(plugin: *const LilvPlugin, port: *const LilvPort, property: *const LilvNode) -> bool;
    pub fn lilv_port_supports_event(plugin: *const LilvPlugin, port: *const LilvPort, event_type: *const LilvNode)
    -> bool;
    pub fn lilv_port_get(plugin: *const LilvPlugin, port: *const LilvPort, predicate: *const LilvNode)
    -> *mut LilvNode;

    // --- state -------------------------------------------------------------------------------
    #[allow(clippy::too_many_arguments)]
    pub fn lilv_state_new_from_instance(
        plugin: *const LilvPlugin,
        instance: *mut LilvInstance,
        map: *mut LV2_URID_Map,
        scratch_dir: *const c_char,
        copy_dir: *const c_char,
        link_dir: *const c_char,
        save_dir: *const c_char,
        get_value: Option<LilvGetPortValueFunc>,
        user_data: *mut c_void,
        flags: u32,
        features: *const *const LV2_Feature,
    ) -> *mut LilvState;
    pub fn lilv_state_new_from_string(world: *mut LilvWorld, map: *mut LV2_URID_Map, s: *const c_char)
    -> *mut LilvState;
    pub fn lilv_state_new_from_world(world: *mut LilvWorld, map: *mut LV2_URID_Map, node: *const LilvNode)
    -> *mut LilvState;
    pub fn lilv_state_to_string(
        world: *mut LilvWorld,
        map: *mut LV2_URID_Map,
        unmap: *mut LV2_URID_Unmap,
        state: *const LilvState,
        uri: *const c_char,
        base_uri: *const c_char,
    ) -> *mut c_char;
    pub fn lilv_state_restore(
        state: *const LilvState,
        instance: *mut LilvInstance,
        set_value: Option<LilvSetPortValueFunc>,
        user_data: *mut c_void,
        flags: u32,
        features: *const *const LV2_Feature,
    );
    pub fn lilv_state_free(state: *mut LilvState);

    // --- UI ----------------------------------------------------------------------------------
    pub fn lilv_ui_get_uri(ui: *const LilvUI) -> *const LilvNode;
    pub fn lilv_ui_get_bundle_uri(ui: *const LilvUI) -> *const LilvNode;
    pub fn lilv_ui_get_binary_uri(ui: *const LilvUI) -> *const LilvNode;
    pub fn lilv_ui_is_supported(
        ui: *const LilvUI,
        supported_func: LilvUISupportedFunc,
        container_type: *const LilvNode,
        ui_type: *mut *const LilvNode,
    ) -> u32;
}
