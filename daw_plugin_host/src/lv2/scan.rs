//! LV2 のプラグインの列挙 (`--scan-plugins` の使い捨てプロセスの中で呼ぶ — `crate::plugin_scan`)。
//!
//! LV2 はポート構成も UI も TTL に書いてあるので、DSO を読まずに (instantiate せずに) DB の行が全部埋まる。
//! CLAP / VST3 のような port probe は要らない (daw_gui の rescan も LV2 には probe を出さない)。

use std::ffi::CString;

use common::plugin_db::PluginEntry;
use common::plugin_format::PluginFormat;
use common::plugin_preset::{PluginPreset, PresetAddr};

use super::ffi;
use super::ports::{self, PortLayout};
use super::ui::UiInfo;
use super::world::{Lv2World, OwnedNode, node_path, node_string, take_node_strings};

/// scan のときにポートの範囲を読む仮の sample rate (`lv2:sampleRate` の範囲を掛けるだけで、DB には載らない)。
const SCAN_SAMPLE_RATE: f64 = 48_000.0;

/// `LV2_PATH` (無ければ lilv の既定) の LV2 プラグインを DB の行に。読めないプラグインはログに残して飛ばす。
pub fn scan_lv2() -> Vec<PluginEntry> {
    let world = match Lv2World::load_all() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = ?e, "LV2 world could not be created");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for plugin in world.all_plugins() {
        let uri = node_string(unsafe { ffi::lilv_plugin_get_uri(plugin) });
        match entry_of(&world, plugin, &uri) {
            Ok(Some(e)) => out.push(e),
            Ok(None) => tracing::debug!(%uri, "LV2 plugin has no audio / MIDI port, not listed"),
            Err(e) => tracing::warn!(error = ?e, %uri, "LV2 scan failed, skipping"),
        }
    }
    tracing::info!(count = out.len(), "scanned LV2 plugins");
    out
}

/// DB の 1 行。音声も MIDI も持たないプラグイン (制御信号だけを加工する — x42 の `Control …` 等) はチェーンに
/// 置いても何も通らないので載せない (`None`)。
fn entry_of(world: &Lv2World, plugin: *const ffi::LilvPlugin, uri: &str) -> anyhow::Result<Option<PluginEntry>> {
    let layout = PortLayout::read(world, plugin, SCAN_SAMPLE_RATE)?;
    let pc = layout.port_config();
    if !(pc.has_audio_input || pc.has_audio_output || pc.has_note_input || pc.has_note_output) {
        return Ok(None);
    }
    let name = Lv2World::plugin_name(plugin, uri);
    let vendor = vendor_of(world, plugin);
    let path = node_path(unsafe { ffi::lilv_plugin_get_bundle_uri(plugin) })
        .ok_or_else(|| anyhow::anyhow!("bundle is not a local file"))?;
    Ok(Some(PluginEntry {
        id: uri.to_string(),
        format: PluginFormat::Lv2,
        name,
        vendor,
        version: String::new(),
        features: ports::db_features(world, plugin, &layout),
        path,
        descriptor_index: 0,
        has_note_input: pc.has_note_input,
        has_note_output: pc.has_note_output,
        has_audio_output: pc.has_audio_output,
        has_audio_input: pc.has_audio_input,
        has_video_input: false,
        has_video_output: false,
        has_embedded_gui: UiInfo::find(world, plugin).is_some_and(|ui| ui.usable()),
    }))
}

/// vendor = `doap:maintainer` の `foaf:name` (lilv の author)、無ければ project (`lv2:project`) の `doap:name`
/// (`lilv_plugin_get_project` が返すのは project の URI — 名前はそこから引く)。
fn vendor_of(world: &Lv2World, plugin: *const ffi::LilvPlugin) -> String {
    if let Some(author) = OwnedNode::from_raw(unsafe { ffi::lilv_plugin_get_author_name(plugin) }) {
        return node_string(author.as_ptr());
    }
    OwnedNode::from_raw(unsafe { ffi::lilv_plugin_get_project(plugin) })
        .and_then(|project| world.objects(project.as_ptr(), world.nodes.doap_name).into_iter().next())
        .unwrap_or_default()
}

/// LV2 のプリセット。
pub fn scan_presets() -> Vec<PluginPreset> {
    let world = match Lv2World::load_all() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = ?e, "LV2 world could not be created");
            return Vec::new();
        }
    };
    presets_in(&world)
}

/// `world` の `pset:Preset` を全部。フォルダは bank の名前。
pub(super) fn presets_in(world: &Lv2World) -> Vec<PluginPreset> {
    let label = |node| world.objects(node, world.nodes.rdfs_label).into_iter().next().filter(|l| !l.is_empty());
    let mut out = Vec::new();
    for plugin in world.all_plugins() {
        let plugin_id = node_string(unsafe { ffi::lilv_plugin_get_uri(plugin) });
        for uri in take_node_strings(unsafe { ffi::lilv_plugin_get_related(plugin, world.nodes.preset) }) {
            let node = CString::new(uri.as_str()).ok().and_then(|c| OwnedNode::from_raw(unsafe { ffi::lilv_new_uri(world.raw(), c.as_ptr()) }));
            let Some(node) = node else { continue };
            // 名前は、ふつう `rdfs:seeAlso` の先に書いてある。
            unsafe { ffi::lilv_world_load_resource(world.raw(), node.as_ptr()) };
            let Some(name) = label(node.as_ptr()) else { continue };
            let mut folder = Vec::new();
            world.for_each_object(node.as_ptr(), world.nodes.preset_bank, |bank| folder.extend(label(bank)));
            folder.truncate(1);
            out.push(PluginPreset { plugin_id: plugin_id.clone(), name, folder, creator: String::new(), tags: Vec::new(), addr: PresetAddr::Lv2 { uri } });
        }
    }
    out
}
