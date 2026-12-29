//! プラグインの state の save / restore の成否。
//!
//! lilv は `LV2_State_Interface::save` / `restore` の戻り値を呼び側へ返さない (`lilv/src/state.c`: save の失敗は集めた値を
//! 捨てた state を返すだけ、restore は見もしない)。間に自分の関数を挟んで控える。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};

use anyhow::Result;
use lv2_sys::{
    LV2_Descriptor, LV2_Feature, LV2_Handle, LV2_State_Handle, LV2_State_Interface, LV2_State_Retrieve_Function, LV2_State_Status,
    LV2_State_Store_Function,
};

use super::audio::RtInstance;
use super::ffi::{self, LilvInstance};
use super::world::Lv2World;

/// state のプロパティ 1 つ (`LV2_State_Store_Function` の引数)。
pub struct Property {
    key: u32,
    value: Vec<u8>,
    ty: u32,
    flags: u32,
}

/// property の値 ([`super::patch`]) の控え。プラグインの state に並べて保存する (プラグインには見えない)。今の値を聞いても
/// 答えないプラグイン (JUCE) の値を、読み込んだ後に知るため。
pub struct ValueNote {
    key: u32,
    ty: u32,
    /// 保存する文、または復元で見つかった文 (1 行 = property の URI と値)。
    text: RefCell<Option<CString>>,
}

impl ValueNote {
    pub fn new<'a>(world: &Lv2World, values: impl Iterator<Item = (&'a str, f32)>) -> Self {
        let text: String = values.filter(|(_, v)| v.is_finite()).map(|(uri, v)| format!("{uri} {v}\n")).collect();
        let text = if text.is_empty() { None } else { CString::new(text).ok() };
        Self { key: world.urid().map(c"urn:daw01:lv2-property-values"), ty: world.urids.atom_string, text: RefCell::new(text) }
    }

    /// property の URI → 値。
    pub fn values(&self) -> HashMap<String, f32> {
        let text = self.text.borrow();
        let lines = text.as_ref().and_then(|t| t.to_str().ok()).unwrap_or("").lines();
        let value = |line: &str| line.rsplit_once(' ').and_then(|(uri, v)| Some((uri.to_string(), v.parse().ok()?)));
        lines.filter_map(value).filter(|(_, v): &(_, f32)| v.is_finite()).collect()
    }
}

/// lilv に渡すインスタンスの handle が指す先。
struct Tap<'a> {
    handle: LV2_Handle,
    iface: *const LV2_State_Interface,
    status: Cell<LV2_State_Status>,
    /// プラグインの save の代わりに、これを保存する。
    kept: Option<&'a [Property]>,
    note: &'a ValueNote,
}

/// `real` の save / restore を呼ぶ lilv の関数を `f` で回し、プラグインの返した status を返す。`kept` があれば、プラグインの
/// save は呼ばずにそれを保存する。`note` は、save では足し、restore では読む (state を持たないプラグインでも)。
///
/// `f` に渡すのは `lilv_state_new_from_instance` / `lilv_state_restore` のための仮のインスタンス (その 2 つは descriptor の
/// `extension_data` と handle しか見ない)。
pub fn with_status<T>(
    real: RtInstance,
    kept: Option<&[Property]>,
    note: &ValueNote,
    f: impl FnOnce(*mut LilvInstance) -> T,
) -> (T, LV2_State_Status) {
    let extension_data = unsafe { (*real.descriptor).extension_data };
    let iface = extension_data.map_or(std::ptr::null(), |e| unsafe { e(lv2_sys::LV2_STATE__interface.as_ptr().cast()) });
    let tap = Tap { handle: real.handle, iface: iface.cast(), status: Cell::new(lv2_sys::LV2_State_Status_LV2_STATE_SUCCESS), kept, note };
    let uri = unsafe { (*real.descriptor).URI };
    let out = with_instance(uri, Some(tap_extension), (&raw const tap).cast_mut().cast(), f);
    (out, tap.status.get())
}

fn with_instance<T>(
    uri: *const c_char,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
    lv2_handle: LV2_Handle,
    f: impl FnOnce(*mut LilvInstance) -> T,
) -> T {
    let descriptor = LV2_Descriptor {
        URI: uri,
        instantiate: None,
        connect_port: None,
        activate: None,
        run: None,
        deactivate: None,
        cleanup: None,
        extension_data,
    };
    let mut instance = LilvInstance { lv2_descriptor: &raw const descriptor, lv2_handle, pimpl: std::ptr::null_mut() };
    f(&raw mut instance)
}

/// 保存した state (Turtle) のプロパティの全部。lilv は一覧を出さないので、振ってある URID を全部引く
/// (読んだ state の鍵は、読むときに同じ表で URID になっている)。
pub fn properties(world: &Lv2World, turtle: &CStr) -> Vec<Property> {
    struct Found<'a> {
        world: &'a Lv2World,
        properties: RefCell<Vec<Property>>,
    }
    unsafe extern "C" fn collect(
        handle: LV2_Handle,
        retrieve: LV2_State_Retrieve_Function,
        state: LV2_State_Handle,
        _: u32,
        _: *const *const LV2_Feature,
    ) -> LV2_State_Status {
        let found = unsafe { &*handle.cast::<Found>() };
        if let Some(retrieve) = retrieve {
            for key in found.world.urid().known() {
                let (mut size, mut ty, mut flags) = (0usize, 0u32, 0u32);
                let value = unsafe { retrieve(state, key, &raw mut size, &raw mut ty, &raw mut flags) };
                if !value.is_null() {
                    let value = unsafe { std::slice::from_raw_parts(value.cast::<u8>(), size) }.to_vec();
                    found.properties.borrow_mut().push(Property { key, value, ty, flags });
                }
            }
        }
        lv2_sys::LV2_State_Status_LV2_STATE_SUCCESS
    }
    unsafe extern "C" fn extension(uri: *const c_char) -> *const c_void {
        static COLLECT: LV2_State_Interface = LV2_State_Interface { save: None, restore: Some(collect) };
        state_interface(uri, &COLLECT)
    }
    let state = unsafe { ffi::lilv_state_new_from_string(world.raw(), world.urid().map_ptr(), turtle.as_ptr()) };
    if state.is_null() {
        return Vec::new();
    }
    let found = Found { world, properties: RefCell::default() };
    with_instance(std::ptr::null(), Some(extension), (&raw const found).cast_mut().cast(), |instance| unsafe {
        ffi::lilv_state_restore(state, instance, None, std::ptr::null_mut(), 0, std::ptr::null());
        ffi::lilv_state_free(state);
    });
    found.properties.into_inner()
}

/// `uri` が `state:interface` なら `iface`。
fn state_interface(uri: *const c_char, iface: &'static LV2_State_Interface) -> *const c_void {
    let state = CStr::from_bytes_with_nul(lv2_sys::LV2_STATE__interface).ok();
    if !uri.is_null() && state == Some(unsafe { CStr::from_ptr(uri) }) { std::ptr::from_ref(iface).cast() } else { std::ptr::null() }
}

/// status を `Result` に。`what` = save / restore。
pub fn check(what: &str, status: LV2_State_Status) -> Result<()> {
    let reason = match status {
        // `NO_PROPERTY` は値が無いだけ: 前の版が保存していない (restore)、まだ選んでいない (save。a-fluidsynth の SF2)。
        lv2_sys::LV2_State_Status_LV2_STATE_SUCCESS | lv2_sys::LV2_State_Status_LV2_STATE_ERR_NO_PROPERTY => return Ok(()),
        lv2_sys::LV2_State_Status_LV2_STATE_ERR_BAD_TYPE => "unsupported type",
        lv2_sys::LV2_State_Status_LV2_STATE_ERR_BAD_FLAGS => "unsupported flags",
        lv2_sys::LV2_State_Status_LV2_STATE_ERR_NO_FEATURE => "missing feature",
        _ => "unknown error",
    };
    anyhow::bail!("LV2 state {what} failed: {reason} ({status})")
}

unsafe extern "C" fn tap_extension(uri: *const c_char) -> *const c_void {
    static TAP: LV2_State_Interface = LV2_State_Interface { save: Some(tap_save), restore: Some(tap_restore) };
    state_interface(uri, &TAP)
}

unsafe extern "C" fn tap_save(
    handle: LV2_Handle,
    store: LV2_State_Store_Function,
    state: LV2_State_Handle,
    flags: u32,
    features: *const *const LV2_Feature,
) -> LV2_State_Status {
    let tap = unsafe { &*handle.cast::<Tap>() };
    if let (Some(text), Some(store)) = (&*tap.note.text.borrow(), store) {
        let text = text.as_bytes_with_nul();
        let flags = (lv2_sys::LV2_State_Flags::LV2_STATE_IS_POD | lv2_sys::LV2_State_Flags::LV2_STATE_IS_PORTABLE).0;
        unsafe { store(state, tap.note.key, text.as_ptr().cast(), text.len(), tap.note.ty, flags) };
    }
    if let (Some(kept), Some(store)) = (tap.kept, store) {
        for p in kept.iter().filter(|p| p.key != tap.note.key) {
            tap.status.set(tap.status.get().max(unsafe { store(state, p.key, p.value.as_ptr().cast(), p.value.len(), p.ty, p.flags) }));
        }
    } else if let Some(save) = unsafe { tap.iface.as_ref() }.and_then(|i| i.save) {
        tap.status.set(unsafe { save(tap.handle, store, state, flags, features) });
    }
    // 失敗を返すと、lilv はもう保存した分まで捨てる (`lilv_state_new_from_instance`)。`NO_PROPERTY` は、値の無い物が
    // あるだけ ([`check`])。
    match tap.status.get() {
        lv2_sys::LV2_State_Status_LV2_STATE_ERR_NO_PROPERTY => lv2_sys::LV2_State_Status_LV2_STATE_SUCCESS,
        status => status,
    }
}

unsafe extern "C" fn tap_restore(
    handle: LV2_Handle,
    retrieve: LV2_State_Retrieve_Function,
    state: LV2_State_Handle,
    flags: u32,
    features: *const *const LV2_Feature,
) -> LV2_State_Status {
    let tap = unsafe { &*handle.cast::<Tap>() };
    if let Some(retrieve) = retrieve {
        let (mut size, mut ty, mut flags) = (0usize, 0u32, 0u32);
        let found = unsafe { retrieve(state, tap.note.key, &raw mut size, &raw mut ty, &raw mut flags) };
        if !found.is_null() && ty == tap.note.ty {
            let text = unsafe { std::slice::from_raw_parts(found.cast::<u8>(), size) };
            *tap.note.text.borrow_mut() = CStr::from_bytes_until_nul(text).ok().map(CStr::to_owned);
        }
    }
    if let Some(restore) = unsafe { tap.iface.as_ref() }.and_then(|i| i.restore) {
        tap.status.set(unsafe { restore(tap.handle, retrieve, state, flags, features) });
    }
    tap.status.get()
}
