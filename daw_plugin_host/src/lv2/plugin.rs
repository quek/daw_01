//! LV2 インスタンスの main half (`plugin_instance::LoadedPlugin`)。
//!
//! 一次情報: `lv2.h` (instantiate / activate / deactivate / cleanup の順と threading class)、`state.h` + lilv.h の
//! `lilv_state_*` (状態の保存 / 復元)、`lv2core.ttl` (`lv2:requiredFeature`)、`state.meta.ttl`
//! (`state:loadDefaultState`)。
//!
//! # LV2 と daw_01 の lifecycle の違い
//!
//! LV2 は **instantiate に sample rate と block 長 (options) が要り**、後から変えられない。daw_01 の lifecycle
//! (load → state_load → activate(sr, max) …) に合わせて、load ではそのときの session の形式で instantiate し、
//! activate がそれと違う形式で来たら (session の sample rate の変更) 状態を写して instantiate し直す
//! ([`Lv2Plugin::reinstantiate`])。activate は registry から外して quiesce した区間で呼ばれるので、audio half の
//! 差し替えもそこで済む。
//!
//! # 状態
//!
//! lilv の state (`lilv_state_new_from_instance` → `lilv_state_to_string`) の Turtle をそのまま bytes にする。中身は
//! 入力の制御ポートの値と、`state:interface` を持つプラグインの内部状態。復元はその逆
//! (`lilv_state_new_from_string` → `lilv_state_restore`)。`state.h`: save は audio の関数と並行に呼んでよいが、
//! restore は Instantiation class (`run` / `work` と並行に呼べない) — daw_01 は読み込み直後 (publish 前) と
//! instantiate し直した直後にだけ restore し、worker の gate ([`super::worker::Worker::instantiation_lock`]) を持つ。

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::{Arc, MutexGuard};

use anyhow::{Context, Result};

use common::model::ParamKey;
use common::plugin_preset::PresetAddr;
use common::protocol::{PluginParamInfo, RenderMode};

use crate::plugin_instance::{
    AudioHalf, AudioProcessorHalf, EditorSizer, HostCallbacks, IdleRate, LoadAudioFormat, LoadedPlugin,
};
use crate::process_scaffold::{parallel_out_count, side_chain_count};

use super::audio::{ControlShared, Lv2AudioHalf, RtInstance};
use super::features::{self, HostFeatures};
use super::ffi::{self, LilvInstance, LilvPlugin};
use super::ports::{PortKind, PortLayout};
use super::state::ValueNote;
use super::time::TimeUrids;
use super::ui::{InstantiateArgs, UiInfo, UiInstance, UiLibrary, UiLink};
use super::worker::{Worker, WorkerRt};
use super::world::{Lv2World, OwnedNode, Urids, take_node_strings};

/// lilv の state を Turtle にするときの state の URI (lilv.h `lilv_state_to_string` の `uri`。中身の識別には使わない)。
const STATE_URI: &CStr = c"urn:daw01:lv2-state";

/// `LilvInstance` と、それに渡した feature / worker の持ち主。drop の順: worker のスレッドを止める (`work()` は
/// インスタンスを呼ぶ) → `lilv_instance_free` (= プラグインの `cleanup`) → worker / feature の中身 (プラグインが
/// 握るポインタの先 — フィールドは `Drop::drop` の後に宣言順で落ちる)。
struct Instance {
    raw: *mut LilvInstance,
    format: LoadAudioFormat,
    worker: Option<Worker>,
    features: Box<HostFeatures>,
}

impl Instance {
    /// instantiate する。worker を使うプラグインなら、audio half の口 ([`WorkerRt`]) も返す。
    fn new(
        world: &Lv2World,
        plugin: *const LilvPlugin,
        name: &str,
        format: LoadAudioFormat,
        layout: &PortLayout,
    ) -> Result<(Self, Option<WorkerRt>)> {
        let nodes = &world.nodes;
        let uses_worker = unsafe {
            ffi::lilv_plugin_has_feature(plugin, nodes.worker_schedule)
                || ffi::lilv_plugin_has_extension_data(plugin, nodes.worker_interface)
        };
        let mut worker = if uses_worker { Some(Worker::new(name)?) } else { None };
        let features = HostFeatures::new(world, name, format, layout.max_atom_capacity(), worker.as_ref());
        let raw = unsafe { ffi::lilv_plugin_instantiate(plugin, format.sample_rate, features.as_ptr()) };
        anyhow::ensure!(!raw.is_null(), "LV2 instantiate returned NULL ({name})");
        let mut inst = Self { raw, format, worker: None, features };
        anyhow::ensure!(!inst.rt().descriptor.is_null(), "LV2 instance has no descriptor ({name})");
        let worker_rt = match worker.as_mut() {
            Some(w) => {
                let iface = inst.extension_data(lv2_sys::LV2_WORKER__interface).cast::<lv2_sys::LV2_Worker_Interface>();
                Some(w.bind(iface, inst.rt().handle)?)
            }
            None => None,
        };
        inst.worker = worker;
        Ok((inst, worker_rt))
    }

    fn rt(&self) -> RtInstance {
        let i = unsafe { &*self.raw };
        RtInstance { descriptor: i.lv2_descriptor, handle: i.lv2_handle }
    }

    fn descriptor(&self) -> &lv2_sys::LV2_Descriptor {
        unsafe { &*self.rt().descriptor }
    }

    /// `LV2_Descriptor::extension_data` (`uri` は NUL 終端)。無ければ null。
    fn extension_data(&self, uri: &[u8]) -> *const c_void {
        match self.descriptor().extension_data {
            Some(f) => unsafe { f(uri.as_ptr().cast::<c_char>()) },
            None => std::ptr::null(),
        }
    }

    /// Instantiation class の関数を呼ぶ間持つ (worker の `work()` と並行に呼ばない — `super::worker`)。
    fn instantiation_lock(&self) -> Option<MutexGuard<'_, ()>> {
        self.worker.as_ref().map(Worker::instantiation_lock)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(w) = &mut self.worker {
            w.stop();
        }
        unsafe { ffi::lilv_instance_free(self.raw) };
    }
}

/// ロード済みの LV2 プラグイン (main half)。フィールドの順 = drop の順: UI (DSP のインスタンス (`instance-access`) と
/// `ui_link` を握る) → `ui_link` → インスタンス → world。
pub struct Lv2Plugin {
    ui: Option<Box<UiInstance>>,
    /// `gui_create_embedded` で読んだ UI の DSO (親窓が分かる `gui_set_parent` で instantiate する)。
    ui_lib: Option<UiLibrary>,
    /// UI ⇄ DSP の口 (UI を持つプラグインだけ。`write_function` の controller 等が指す先)。
    ui_link: Option<Box<UiLink>>,
    /// 次に UI を作るときの `ui:scaleFactor` (`gui_set_scale`)。
    ui_scale: f64,
    /// 埋め込める UI (TTL から。無ければ Par パネルで触る)。
    ui_info: Option<UiInfo>,
    instance: Instance,
    world: Arc<Lv2World>,
    plugin: *const LilvPlugin,
    uri: String,
    name: String,
    layout: Arc<PortLayout>,
    shared: Arc<ControlShared>,
    audio: Arc<AudioHalf>,
    active: bool,
    processing: bool,
    callbacks: HostCallbacks,
    /// 最後にホストへ知らせた latency (`idle` が latency ポートの変化を見張る — LV2 には変化の通知が無い)。
    reported_latency: u32,
    /// instantiate し直した後に戻せなかった状態。保存にはこれを返す。
    unrestored: Option<CString>,
    /// 最後に読み込んだ・保存できた状態。プラグインの save が失敗したら、プロパティ (選んだファイルなど) はここから取る。
    last_state: RefCell<Option<CString>>,
}

// SAFETY: lilv の world / plugin / instance は plugin-main スレッドからだけ呼ぶ (main half は plugin-main が所有する)。
unsafe impl Send for Lv2Plugin {}

impl Lv2Plugin {
    /// `uri` のプラグインを `bundle` (DB の path) から読み、`format` で instantiate する。
    pub fn load(
        world: Arc<Lv2World>,
        bundle: &Path,
        uri: &str,
        format: LoadAudioFormat,
        callbacks: HostCallbacks,
    ) -> Result<Self> {
        let plugin = world.find_plugin(uri, bundle)?;
        let name = Lv2World::plugin_name(plugin, uri);
        check_required_features(plugin).with_context(|| format!("LV2 plugin {name}"))?;
        let layout = Arc::new(PortLayout::read(&world, plugin, format.sample_rate)?);
        let (instance, worker_rt) = Instance::new(&world, plugin, &name, format, &layout)?;
        let shared = ControlShared::new(&layout);
        let urids: Urids = world.urids;
        let time_urids = TimeUrids::new(world.urid(), &urids);
        let ui_info = UiInfo::find(&world, plugin).filter(UiInfo::usable);
        let (ui_link, dsp_link) = match ui_info {
            Some(_) => {
                let (link, dsp, ring_bytes) =
                    UiLink::new(Arc::clone(&layout), Arc::clone(&shared), callbacks.clone(), urids.event_transfer);
                (Some(link), Some((dsp, ring_bytes)))
            }
            None => (None, None),
        };
        let half =
            Lv2AudioHalf::new(instance.rt(), worker_rt, Arc::clone(&layout), Arc::clone(&shared), urids, time_urids, dsp_link);
        let audio = AudioHalf::new(Box::new(half));
        tracing::info!(
            plugin = %name,
            %uri,
            ports = layout.ports.len(),
            props = layout.props.len(),
            audio_in = layout.main_in.len(),
            audio_out = layout.main_out.len(),
            aux_in = layout.aux_in.len(),
            aux_out = layout.aux_out.len(),
            midi_in = layout.midi_in.is_some(),
            midi_out = layout.midi_out.is_some(),
            ui = ui_info.is_some(),
            worker = instance.worker.is_some(),
            "LV2 plugin instantiated"
        );
        let mut me = Self {
            ui: None,
            ui_lib: None,
            ui_link,
            ui_scale: 1.0,
            ui_info,
            instance,
            world,
            plugin,
            uri: uri.to_string(),
            name,
            layout,
            shared,
            audio,
            active: false,
            processing: false,
            callbacks,
            reported_latency: 0,
            unrestored: None,
            last_state: RefCell::default(),
        };
        me.load_default_state();
        Ok(me)
    }

    /// # Safety
    /// [`AudioHalf::get`] と同じ: registry に出す前か、外して quiesce した区間だけ。
    #[allow(clippy::mut_from_ref)] // UnsafeCell 経由。契約は Safety 節。
    pub(super) unsafe fn audio_half_mut(&self) -> &mut Lv2AudioHalf {
        // `audio` の中身は load で入れた `Lv2AudioHalf` (trait object の data pointer がその実体)。
        let half: *mut dyn AudioProcessorHalf = unsafe { self.audio.get() };
        unsafe { &mut *half.cast::<Lv2AudioHalf>() }
    }

    /// 入力の制御ポートの値 (基準値の写し — 保存されるのはこれ)。
    #[cfg(test)]
    pub(super) fn control_value(&self, port: u32) -> Option<f32> {
        self.shared.get(port)
    }

    /// インスタンスの `extension_data` を差し替える (worker と UI は使わないプラグインで)。
    #[cfg(test)]
    pub(super) fn replace_extension_data(&self, f: unsafe extern "C" fn(*const c_char) -> *const c_void) {
        let descriptor = lv2_sys::LV2_Descriptor { extension_data: Some(f), ..*self.instance.descriptor() };
        unsafe { (*self.instance.raw).lv2_descriptor = Box::leak(Box::new(descriptor)) };
    }

    /// `run` と `connect_port` を差し替える (worker を使わないプラグインで、activate の前に)。
    #[cfg(test)]
    pub(super) fn replace_run(
        &self,
        connect: unsafe extern "C" fn(lv2_sys::LV2_Handle, u32, *mut c_void),
        run: unsafe extern "C" fn(lv2_sys::LV2_Handle, u32),
    ) {
        let descriptor = lv2_sys::LV2_Descriptor { connect_port: Some(connect), run: Some(run), ..*self.instance.descriptor() };
        unsafe { (*self.instance.raw).lv2_descriptor = Box::leak(Box::new(descriptor)) };
        // SAFETY: 検査は registry に出していない = 排他。
        unsafe { self.audio_half_mut() }.set_instance(self.instance.rt(), None, Arc::clone(&self.layout));
    }

    #[cfg(test)]
    pub(super) fn urids(&self) -> Urids {
        self.world.urids
    }

    #[cfg(test)]
    pub(super) fn world_urid(&self) -> &super::world::UridMapper {
        self.world.urid()
    }

    /// 作り直した実体に `saved` を戻せなかった後にする。
    #[cfg(test)]
    pub(super) fn leave_unrestored(&mut self, saved: &[u8]) {
        self.unrestored = Some(CString::new(saved).unwrap());
    }

    /// 直近の `run` に渡した制御ポートの値。
    #[cfg(test)]
    pub(super) fn dsp_value(&self, port: u32) -> f32 {
        // SAFETY: 検査は registry に出していない = 排他。
        unsafe { self.audio_half_mut() }.control_port(port)
    }

    #[cfg(test)]
    pub(super) fn ui_link(&self) -> Option<&UiLink> {
        self.ui_link.as_deref()
    }

    /// 違う sample rate / block 長で instantiate し直し、状態を写す (module doc)。deactivate 済みで呼ぶ。
    fn reinstantiate(&mut self, format: LoadAudioFormat) -> Result<()> {
        // 開いている UI は古いインスタンス (`instance-access`) を握っているので先に閉じ、ホストに窓を閉じさせる。
        if self.ui.is_some() {
            self.gui_destroy();
            (self.callbacks.on_closed)();
        }
        let (saved, failed) = self.save_state_string()?;
        if let Some(reason) = failed {
            tracing::warn!(plugin = %self.name, %reason, "LV2 state was only partly carried over to the new instance");
            (self.callbacks.on_state_not_carried)(reason);
        }
        // `lv2:sampleRate` のポートの範囲は sample rate の倍数 — 新しい rate で読み直す。
        let mut layout = PortLayout::read(&self.world, self.plugin, format.sample_rate)?;
        layout.number_params(self.layout.ids.keys());
        let layout = Arc::new(layout);
        let (new, worker_rt) = Instance::new(&self.world, self.plugin, &self.name, format, &layout)?;
        // 古いインスタンスはここで畳まれる (worker を止めて cleanup)。audio half を **restore より先に** 新しい方へ
        // 向ける (restore が失敗しても解放済みのインスタンスを指したまま残さない)。
        self.instance = new;
        // SAFETY: activate の中 = quiesced window か publish 前。
        unsafe { self.audio_half_mut().set_instance(self.instance.rt(), worker_rt, Arc::clone(&layout)) };
        if let Some(link) = &mut self.ui_link {
            link.set_layout(Arc::clone(&layout));
        }
        let ranges_changed = layout.ports.iter().any(|p| p.sample_rate_relative);
        self.layout = layout;
        if let Err(e) = self.restore_state_string(&saved) {
            // 既定のままになった中身で、曲の設定を上書きしない。
            self.unrestored = Some(saved);
            return Err(e);
        }
        if ranges_changed {
            // param の範囲が変わった — daw_gui に param 一覧を取り直させる (CLAP の `params.rescan` と同じ口)。
            (self.callbacks.on_params_rescan)(crate::host_notify::Rescan::List);
        }
        tracing::info!(plugin = %self.name, sample_rate = format.sample_rate, max_frames = format.max_frames, "LV2 re-instantiated");
        Ok(())
    }

    /// state の保存 / 復元でポートの値を受け渡す文脈 (lilv の callback の `user_data`)。
    fn port_value_ctx(&self) -> PortValueCtx<'_> {
        PortValueCtx { layout: &self.layout, shared: &self.shared, urids: &self.world.urids, scratch: std::cell::Cell::new(0.0) }
    }

    /// lilv の state を Turtle の文字列で。プラグインの save が失敗したら、ポートの値は今の物、プロパティは最後に読み込んだ・
    /// 保存できた物にして (無ければ無し)、理由も返す。
    fn save_state_string(&self) -> Result<(CString, Option<String>)> {
        if let Some(kept) = &self.unrestored {
            return Ok((kept.clone(), None));
        }
        let (state, status) = self.state_string(None)?;
        let Err(failed) = super::state::check("save", status) else {
            self.last_state.replace(Some(state.clone()));
            return Ok((state, None));
        };
        let state = match &*self.last_state.borrow() {
            Some(last) => {
                let (state, status) = self.state_string(Some(&super::state::properties(&self.world, last)))?;
                super::state::check("save", status)?;
                state
            }
            None => state,
        };
        Ok((state, Some(failed.to_string())))
    }

    /// 今の状態 (Turtle) と、プラグインの save の status。`kept` = プラグインに聞かずに入れるプロパティ。
    fn state_string(&self, kept: Option<&[super::state::Property]>) -> Result<(CString, lv2_sys::LV2_State_Status)> {
        let urid = self.world.urid();
        let ctx = self.port_value_ctx();
        let value = |(slot, uri)| Some((uri, self.shared.get(slot)?));
        let note = ValueNote::new(&self.world, self.prop_uris().filter_map(value));
        let flags = (lv2_sys::LV2_State_Flags::LV2_STATE_IS_POD | lv2_sys::LV2_State_Flags::LV2_STATE_IS_PORTABLE).0;
        let (state, status) = super::state::with_status(self.instance.rt(), kept, &note, |instance| unsafe {
            ffi::lilv_state_new_from_instance(
                self.plugin,
                instance,
                urid.map_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                Some(get_port_value),
                std::ptr::from_ref(&ctx).cast_mut().cast::<c_void>(),
                flags,
                self.instance.features.main_thread_ptr(),
            )
        });
        anyhow::ensure!(!state.is_null(), "lilv_state_new_from_instance failed");
        let s = unsafe {
            ffi::lilv_state_to_string(self.world.raw(), urid.map_ptr(), urid.unmap_ptr(), state, STATE_URI.as_ptr(), std::ptr::null())
        };
        unsafe { ffi::lilv_state_free(state) };
        anyhow::ensure!(!s.is_null(), "lilv_state_to_string failed");
        let out = unsafe { CStr::from_ptr(s) }.to_owned();
        unsafe { ffi::lilv_free(s.cast()) };
        Ok((out, status))
    }

    fn restore_state_string(&mut self, turtle: &CStr) -> Result<()> {
        let urid = self.world.urid();
        let state = unsafe { ffi::lilv_state_new_from_string(self.world.raw(), urid.map_ptr(), turtle.as_ptr()) };
        anyhow::ensure!(!state.is_null(), "not a valid LV2 state (lilv_state_new_from_string failed)");
        self.last_state.replace(Some(turtle.to_owned()));
        self.restore_state(state)?;
        self.unrestored = None;
        Ok(())
    }

    /// `state:loadDefaultState` を使うプラグインに、TTL の既定の状態 (`state:state`) を入れる (`state.meta.ttl`:
    /// 「the host MUST restore the default state after instantiating the plugin but before calling run()」)。
    /// lilv.h `lilv_state_new_from_world`: plugin の URI を渡すとその既定の状態を返す。
    fn load_default_state(&mut self) {
        let nodes = &self.world.nodes;
        if !unsafe { ffi::lilv_plugin_has_feature(self.plugin, nodes.load_default_state) } {
            return;
        }
        let urid = self.world.urid();
        let uri = unsafe { ffi::lilv_plugin_get_uri(self.plugin) };
        let state = unsafe { ffi::lilv_state_new_from_world(self.world.raw(), urid.map_ptr(), uri) };
        if state.is_null() {
            tracing::warn!(plugin = %self.name, "plugin uses state:loadDefaultState but has no default state");
            return;
        }
        match self.restore_state(state) {
            Ok(()) => tracing::info!(plugin = %self.name, "LV2 default state restored"),
            Err(e) => tracing::warn!(plugin = %self.name, error = %e, "LV2 default state not restored"),
        }
    }

    /// `state` を復元して free する (Instantiation class — worker の gate を持つ)。失敗しても、制御ポートの値は入っている。
    fn restore_state(&mut self, state: *mut ffi::LilvState) -> Result<()> {
        let ctx = self.port_value_ctx();
        let note = ValueNote::new(&self.world, std::iter::empty());
        let gate = self.instance.instantiation_lock();
        let ((), status) = super::state::with_status(self.instance.rt(), None, &note, |instance| unsafe {
            ffi::lilv_state_restore(
                state,
                instance,
                Some(set_port_value),
                std::ptr::from_ref(&ctx).cast_mut().cast::<c_void>(),
                0,
                self.instance.features.main_thread_ptr(),
            );
            ffi::lilv_state_free(state);
        });
        drop(gate);
        self.take_noted_values(&note);
        super::state::check("restore", status)
    }

    /// property の (slot, URI)。
    fn prop_uris(&self) -> impl Iterator<Item = (u32, &str)> {
        (self.layout.ports.len() as u32..).zip(self.layout.props.iter().map(|p| p.uri.as_str()))
    }

    /// 状態を戻した後の property の値。プラグインが自分で戻すなら、控えの無い値は分からない。戻さないなら、控えの値
    /// (無ければ挿した直後の値) を送る。
    fn take_noted_values(&self, note: &ValueNote) {
        if self.layout.props.is_empty() {
            return;
        }
        let restores = !self.instance.extension_data(lv2_sys::LV2_STATE__interface).is_null();
        let noted = note.values();
        for ((slot, uri), prop) in self.prop_uris().zip(&self.layout.props) {
            let missing = if restores { f32::NAN } else { prop.fresh };
            self.shared.store(slot, noted.get(uri).map_or(missing, |v| v.clamp(prop.min, prop.max)));
        }
        // SAFETY: restore は publish 前か quiesced window だけ (module doc)。
        unsafe { self.audio_half_mut() }.restart_props(!restores);
    }

    /// プラグインの側で変わった property の値を、ホストへ知らせる。
    fn report_moved_values(&self) {
        let mut told = false;
        let mut by_hand = false;
        self.shared.take_moved(|slot, value, hand| {
            if let Some(id) = self.layout.ids.of(slot).filter(|_| hand) {
                (self.callbacks.on_param_value)(id, f64::from(value));
            }
            by_hand |= hand;
            told |= !hand;
        });
        if by_hand {
            self.callbacks.report_user_change("lv2 patch:Set");
        }
        if told {
            (self.callbacks.on_params_rescan)(crate::host_notify::Rescan::Values);
        }
    }

    fn call_activate(&self) {
        if let Some(activate) = self.instance.descriptor().activate {
            unsafe { activate(self.instance.rt().handle) };
        }
    }

    fn call_deactivate(&self) {
        if let Some(deactivate) = self.instance.descriptor().deactivate {
            unsafe { deactivate(self.instance.rt().handle) };
        }
    }
}

/// `lv2:requiredFeature` のうちこのホストが満たさないもの (`features::SUPPORTED`) があれば読まない。
fn check_required_features(plugin: *const LilvPlugin) -> Result<()> {
    let required = take_node_strings(unsafe { ffi::lilv_plugin_get_required_features(plugin) });
    let missing: Vec<String> = required.into_iter().filter(|u| !features::uri_in(features::SUPPORTED, u)).collect();
    anyhow::ensure!(missing.is_empty(), "requires unsupported LV2 features: {}", missing.join(", "));
    Ok(())
}

/// state の保存 / 復元でポートの値を受け渡す文脈 (lilv の callback の `user_data`)。
struct PortValueCtx<'a> {
    layout: &'a PortLayout,
    shared: &'a ControlShared,
    urids: &'a Urids,
    /// `get_port_value` が返すポインタの置き場 (lilv はすぐ写す)。
    scratch: std::cell::Cell<f32>,
}

/// `LilvGetPortValueFunc`: 入力の制御ポートの値 (変調を畳む前の基準値)。
unsafe extern "C" fn get_port_value(symbol: *const c_char, user_data: *mut c_void, size: *mut u32, type_: *mut u32) -> *const c_void {
    if symbol.is_null() || user_data.is_null() || size.is_null() || type_.is_null() {
        return std::ptr::null();
    }
    let ctx = unsafe { &*user_data.cast::<PortValueCtx<'_>>() };
    let Some(v) = ctx.layout.index_of_symbol(unsafe { CStr::from_ptr(symbol) }).and_then(|i| ctx.shared.get(i)) else {
        return std::ptr::null();
    };
    ctx.scratch.set(v);
    unsafe {
        *size = std::mem::size_of::<f32>() as u32;
        *type_ = ctx.urids.atom_float;
    }
    ctx.scratch.as_ptr().cast::<c_void>().cast_const()
}

/// `LilvSetPortValueFunc`: 復元した入力の制御ポートの値。atom の数値型 (Float / Double / Int / Long / Bool) を型で読む。
unsafe extern "C" fn set_port_value(symbol: *const c_char, user_data: *mut c_void, value: *const c_void, size: u32, type_: u32) {
    if symbol.is_null() || user_data.is_null() || value.is_null() {
        return;
    }
    let ctx = unsafe { &*user_data.cast::<PortValueCtx<'_>>() };
    let Some(index) = ctx.layout.index_of_symbol(unsafe { CStr::from_ptr(symbol) }) else {
        return;
    };
    if !ctx.layout.ports.get(index as usize).is_some_and(|p| p.input && matches!(p.kind, PortKind::Control { .. })) {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(value.cast::<u8>(), size as usize) };
    if let Some(v) = ctx.urids.number(type_, bytes) {
        ctx.shared.set_from_main(index, v);
    }
}

impl LoadedPlugin for Lv2Plugin {
    fn id(&self) -> &str {
        &self.uri
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn audio_half(&self) -> Arc<AudioHalf> {
        Arc::clone(&self.audio)
    }

    fn activate(&mut self, sample_rate: f64, _min_frames: u32, max_frames: u32) -> Result<()> {
        anyhow::ensure!(!self.active, "plugin already active");
        let f = self.instance.format;
        if f.sample_rate != sample_rate || f.max_frames < max_frames {
            self.reinstantiate(LoadAudioFormat { sample_rate, max_frames })?;
        } else if let Some(kept) = self.unrestored.clone() {
            // 前の作り直しで戻せなかった設定のまま鳴らさない (失敗すれば、呼び側が新しい実体で作り直す)。
            self.restore_state_string(&kept)?;
        }
        {
            let _gate = self.instance.instantiation_lock();
            self.call_activate();
        }
        self.active = true;
        // SAFETY: activate は quiesced window か publish 前にだけ呼ばれる (呼び側の契約)。buffer を確保して繋ぎ、
        // `run(0)` で latency 等の出力ポートを埋める。
        unsafe { self.audio_half_mut().on_activate(sample_rate, max_frames) };
        self.reported_latency = self.shared.latency();
        tracing::info!(plugin = %self.name, sample_rate, max_frames, "LV2 plugin activated");
        Ok(())
    }

    fn deactivate(&mut self) {
        if !self.active {
            return;
        }
        {
            let _gate = self.instance.instantiation_lock();
            self.call_deactivate();
        }
        self.active = false;
    }

    fn start_processing(&mut self) -> Result<()> {
        anyhow::ensure!(self.active, "plugin not active");
        self.processing = true;
        // SAFETY: quiesced window。
        unsafe { self.audio_half_mut().set_processing(true) };
        Ok(())
    }

    fn stop_processing(&mut self) {
        self.processing = false;
        // SAFETY: quiesced window。
        unsafe { self.audio_half_mut().set_processing(false) };
    }

    /// LV2 に reset は無い。deactivate → activate が「履歴に依る状態を捨てる」(`lv2.h` `activate`: 「the plugin instance
    /// MUST reset all state information dependent on the history of the plugin instance」)。detach + quiesce 済みで呼ばれる。
    fn reset(&mut self) {
        if !self.active {
            return;
        }
        let _gate = self.instance.instantiation_lock();
        self.call_deactivate();
        self.call_activate();
    }

    /// 書き出し (offline) の間は `lv2:freeWheeling` のポートに 1 を立て、worker をその場で回す。
    fn set_render_mode(&mut self, mode: RenderMode) -> bool {
        let offline = mode == RenderMode::Offline;
        self.shared.set_freewheel(offline);
        if let Some(w) = &self.instance.worker {
            w.set_offline(offline);
        }
        false
    }

    /// `lv2:reportsLatency` の出力ポートの値 (activate の `run(0)` と、各 `run` の後に更新される)。
    fn query_latency(&mut self) -> u32 {
        self.reported_latency = self.shared.latency();
        self.reported_latency
    }

    /// UI が開いている間は UI の描画に追従し、latency ポートか property があればその変化を見張る (`idle`)。
    fn idle_rate(&self) -> IdleRate {
        if self.ui.is_some() {
            IdleRate::Fast
        } else if self.layout.latency_port.is_some() || !self.layout.props.is_empty() {
            IdleRate::Slow
        } else {
            IdleRate::None
        }
    }

    fn idle(&mut self) {
        if let Some(ui) = &mut self.ui {
            ui.tick();
        }
        self.report_moved_values();
        if self.active && self.shared.latency() != self.reported_latency {
            // ホストが `query_latency` で取り直し、daw_audio が PDC を組み直す (CLAP の `latency.changed` と同じ口)。
            (self.callbacks.on_latency_changed)();
        }
    }

    fn enumerate_params(&self) -> Vec<PluginParamInfo> {
        self.layout.params()
    }

    fn param_text(&self, id: u32, value: f64) -> Option<String> {
        let (text, stepped) = self.layout.value_text(id)?;
        text.text(value, stepped)
    }

    fn param_from_text(&self, id: u32, text: &str) -> Option<f64> {
        self.layout.value_text(id)?.0.value(text)
    }

    /// 値はホストが持つか、変わるたびに取り込んであるので、変調の基準値は合わせ直さなくてよい。分からない property の値は
    /// 返さない。
    fn ask_param_values(&self) -> Vec<(u32, f64)> {
        let known = |slot| self.shared.get(slot).filter(|v| v.is_finite()).map(f64::from);
        (0..self.layout.slot_count() as u32).filter_map(|slot| Some((self.layout.ids.of(slot)?, known(slot)?))).collect()
    }

    fn param_keys(&self) -> Vec<ParamKey> {
        self.layout.ids.keys().to_vec()
    }

    fn restore_param_keys(&mut self, keys: &[ParamKey]) {
        let mut layout = PortLayout::clone(&self.layout);
        layout.number_params(keys);
        self.layout = Arc::new(layout);
        // SAFETY: publish 前 (trait の契約)。
        unsafe { self.audio_half_mut().set_layout(Arc::clone(&self.layout)) };
        if let Some(link) = &mut self.ui_link {
            link.set_layout(Arc::clone(&self.layout));
        }
    }

    fn editor_touch(&self) -> u64 {
        self.callbacks.editor_session.touch()
    }

    fn unprocessed_edits(&self) -> Option<u32> {
        // この順で読む: 取り出した側は、頼んだ仕事を数えてから `taking` を降ろす。
        let atoms = self.ui_link.as_ref().is_some_and(|link| link.has_unprocessed_atoms());
        let waiting = self.processing && (atoms || self.edits_wait_for_worker());
        waiting.then_some(crate::plugin_instance::MIN_BLOCK_FRAMES)
    }

    fn edits_wait_for_worker(&self) -> bool {
        self.instance.worker.as_ref().is_some_and(Worker::has_unfinished_edits)
    }

    fn state_save(&self) -> Result<Option<Vec<u8>>> {
        Ok(self.state_save_partial()?.0)
    }

    fn state_save_partial(&self) -> Result<(Option<Vec<u8>>, Option<String>)> {
        let (saved, failed) = self.save_state_string()?;
        Ok((Some(saved.into_bytes()), failed))
    }

    /// 読み込み直後 (activate の前) にだけ呼ばれる。restore は `run` と並行に呼べない (module doc)。
    fn state_load(&mut self, data: &[u8]) -> Result<()> {
        anyhow::ensure!(!self.processing, "LV2 state restore while processing is not allowed (state.h: Instantiation class)");
        let turtle = CString::new(data).context("LV2 state contains NUL")?;
        self.restore_state_string(&turtle)
    }

    fn load_preset(&mut self, preset: &PresetAddr) -> Result<()> {
        let PresetAddr::Lv2 { uri } = preset else { anyhow::bail!("not an LV2 preset") };
        let uri = CString::new(uri.as_str()).context("preset URI contains NUL")?;
        let world = self.world.raw();
        let node = OwnedNode::from_raw(unsafe { ffi::lilv_new_uri(world, uri.as_ptr()) }).context("not a URI")?;
        // プリセットの中身は `rdfs:seeAlso` の先にある。
        anyhow::ensure!(unsafe { ffi::lilv_world_load_resource(world, node.as_ptr()) } >= 0, "the preset file cannot be read");
        let state = unsafe { ffi::lilv_state_new_from_world(world, self.world.urid().map_ptr(), node.as_ptr()) };
        anyhow::ensure!(!state.is_null(), "the preset is not in the LV2 bundles");
        self.restore_state(state)
    }

    fn aux_output_port_count(&self) -> usize {
        parallel_out_count(self.layout.aux_out.len())
    }

    fn aux_input_port_count(&self) -> usize {
        side_chain_count(self.layout.aux_in.len())
    }

    fn port_config(&self) -> Option<common::port_config::PortConfig> {
        Some(self.layout.port_config())
    }

    /// X11 の UI があり、このホストが満たさない必須 feature が無い (`super::ui`)。
    fn gui_is_embed_supported(&self) -> bool {
        self.ui_link.is_some()
    }

    /// UI の DSO を読む。instantiate は親窓が要るので `gui_set_parent` で (`ui:parent`)。
    fn gui_create_embedded(&mut self) -> Result<()> {
        anyhow::ensure!(self.ui.is_none(), "LV2 UI already open");
        let info = self.ui_info.as_ref().context("plugin has no embeddable (X11) LV2 UI")?;
        self.ui_lib = Some(UiLibrary::load(info)?);
        Ok(())
    }

    fn gui_get_size(&self) -> Option<(u32, u32)> {
        match &self.ui {
            Some(ui) => ui.size(),
            None => self.ui_lib.as_ref().and_then(UiLibrary::size),
        }
    }

    /// `ui:scaleFactor` で UI へ渡す (instantiate の option)。UI がそれに合わせて自分の大きさを名乗る。
    fn gui_set_scale(&mut self, scale: f64) -> Result<bool> {
        self.ui_scale = scale;
        Ok(true)
    }

    fn gui_set_parent(&mut self, window: u64) -> Result<()> {
        let lib = self.ui_lib.take().context("gui_create_embedded was not called")?;
        let link = self.ui_link.as_deref().context("plugin has no LV2 UI link")?;
        let plugin_uri = CString::new(self.uri.as_str()).context("plugin URI contains NUL")?;
        // instantiate の中から `ui:resize` を投げる UI があるので、窓は呼ぶ前に公開しておく (CLAP の `set_parent` /
        // VST3 の `attached` と同じ理由)。
        self.callbacks.editor_window_id.store(window, std::sync::atomic::Ordering::Release);
        self.callbacks.editor_session.open();
        let args = InstantiateArgs {
            world: &self.world,
            plugin_uri: &plugin_uri,
            instance: self.instance.rt().handle,
            extension_data: self.instance.descriptor().extension_data,
            log: self.instance.features.log_ptr(),
            sample_rate: self.instance.format.sample_rate,
            scale: self.ui_scale,
        };
        self.ui = Some(UiInstance::instantiate(lib, link, window, &args)?);
        Ok(())
    }

    /// X11 の UI は自分の子窓を自分で出す (`ui:parent` の下に作って map する)。
    fn gui_show(&mut self) -> Result<bool> {
        Ok(self.ui.is_some())
    }

    fn gui_hide(&self) -> Result<()> {
        Ok(())
    }

    /// CLAP / VST3 と同じ順: 窓の公開を先に降ろし、UI を畳み、その中で確定した編集まで数えてから session を閉じる。
    fn gui_destroy(&mut self) {
        self.callbacks.editor_window_id.store(0, std::sync::atomic::Ordering::Release);
        self.ui = None;
        self.ui_lib = None;
        if let Some(link) = &self.ui_link {
            link.gestures.release_all(&self.callbacks);
        }
        self.callbacks.editor_session.close();
    }

    fn gui_sizer(&self) -> Option<Box<dyn EditorSizer>> {
        match &self.ui {
            Some(ui) => Some(ui.sizer()),
            None => self.ui_lib.as_ref().map(UiLibrary::sizer),
        }
    }
}

impl Drop for Lv2Plugin {
    fn drop(&mut self) {
        // UI を先に畳む (DSP のインスタンスを握る)。`lv2.h` `cleanup`: activate したなら cleanup の前に deactivate する。
        self.ui = None;
        self.deactivate();
    }
}
