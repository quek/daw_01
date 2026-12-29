//! プラグインの state の save / restore の成否。
//!
//! lilv は `LV2_State_Interface::save` / `restore` の戻り値を呼び側へ返さない (`lilv/src/state.c`: save の失敗は集めた値を
//! 捨てた state を返すだけ、restore は見もしない)。間に自分の関数を挟んで控える。

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};

use anyhow::Result;
use lv2_sys::{
    LV2_Descriptor, LV2_Feature, LV2_Handle, LV2_State_Handle, LV2_State_Interface, LV2_State_Retrieve_Function, LV2_State_Status,
    LV2_State_Store_Function,
};

use super::audio::RtInstance;
use super::ffi::LilvInstance;

/// lilv に渡すインスタンスの handle が指す先。
struct Tap {
    handle: LV2_Handle,
    iface: *const LV2_State_Interface,
    status: Cell<LV2_State_Status>,
}

/// `real` の save / restore を呼ぶ lilv の関数を `f` で回し、プラグインの返した status を返す。
///
/// `f` に渡すのは `lilv_state_new_from_instance` / `lilv_state_restore` のための仮のインスタンス (その 2 つは descriptor の
/// `extension_data` と handle しか見ない)。
pub fn with_status<T>(real: RtInstance, f: impl FnOnce(*mut LilvInstance) -> T) -> (T, LV2_State_Status) {
    let extension_data = unsafe { (*real.descriptor).extension_data };
    let iface = extension_data.map_or(std::ptr::null(), |e| unsafe { e(lv2_sys::LV2_STATE__interface.as_ptr().cast()) });
    let tap = Tap { handle: real.handle, iface: iface.cast(), status: Cell::new(lv2_sys::LV2_State_Status_LV2_STATE_SUCCESS) };
    let descriptor = LV2_Descriptor {
        URI: unsafe { (*real.descriptor).URI },
        instantiate: None,
        connect_port: None,
        activate: None,
        run: None,
        deactivate: None,
        cleanup: None,
        extension_data: if iface.is_null() { None } else { Some(tap_extension) },
    };
    let mut instance =
        LilvInstance { lv2_descriptor: &raw const descriptor, lv2_handle: (&raw const tap).cast_mut().cast(), pimpl: std::ptr::null_mut() };
    let out = f(&raw mut instance);
    (out, tap.status.get())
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
    let state = CStr::from_bytes_with_nul(lv2_sys::LV2_STATE__interface).ok();
    if !uri.is_null() && state == Some(unsafe { CStr::from_ptr(uri) }) { (&raw const TAP).cast() } else { std::ptr::null() }
}

unsafe extern "C" fn tap_save(
    handle: LV2_Handle,
    store: LV2_State_Store_Function,
    state: LV2_State_Handle,
    flags: u32,
    features: *const *const LV2_Feature,
) -> LV2_State_Status {
    let tap = unsafe { &*handle.cast::<Tap>() };
    if let Some(save) = unsafe { (*tap.iface).save } {
        tap.status.set(unsafe { save(tap.handle, store, state, flags, features) });
    }
    tap.status.get()
}

unsafe extern "C" fn tap_restore(
    handle: LV2_Handle,
    retrieve: LV2_State_Retrieve_Function,
    state: LV2_State_Handle,
    flags: u32,
    features: *const *const LV2_Feature,
) -> LV2_State_Status {
    let tap = unsafe { &*handle.cast::<Tap>() };
    if let Some(restore) = unsafe { (*tap.iface).restore } {
        tap.status.set(unsafe { restore(tap.handle, retrieve, state, flags, features) });
    }
    tap.status.get()
}
