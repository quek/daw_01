#![allow(unsafe_op_in_unsafe_fn)]

//! `IBStream` wrappers used for VST3 state save/load.
//!
//! Save path uses `Vst3WriteStream` (a growing `Vec<u8>`); the finished
//! buffer is extracted with `take_buffer()` after `IComponent::getState`
//! returns. Load path uses `Vst3ReadStream` over a borrowed `&[u8]`.
//!
//! The implementations are single-threaded in practice (state save/load
//! runs on the plugin-main thread), but `ComWrapper<C>` requires
//! `C: Send + Sync`, so we use `UnsafeCell` + manual marker impls rather
//! than `RefCell`/`Mutex` to avoid locking inside the plugin's tight
//! IO loop.

use std::cell::UnsafeCell;
use std::ffi::c_void;

use anyhow::{Context, Result};
use com_scrape_types::Class;
use vst3::Steinberg::Vst::{IComponent, IComponentTrait, IEditController, IEditControllerTrait};
use vst3::Steinberg::{
    IBStream, IBStreamTrait,
    int32, int64, kInvalidArgument, kNotImplemented, kResultOk, tresult,
};
use vst3::{ComPtr, ComWrapper};

/// component の今の設定 (`IComponent::getState`)。`None` = 設定を持たない plugin (`kNotImplemented`)。
///
/// ほかの失敗は `Err`: `None` にすると、曲に保存済みの設定が空で上書きされる (`SlotState::error`)。
pub fn component_state(component: &ComPtr<IComponent>) -> Result<Option<Vec<u8>>> {
    let write = ComWrapper::new(Vst3WriteStream::new());
    let stream = write.to_com_ptr::<IBStream>().context("Vst3WriteStream has no IBStream")?;
    let res = unsafe { component.getState(stream.as_ptr()) };
    if res == kNotImplemented {
        return Ok(None);
    }
    anyhow::ensure!(res == kResultOk, "IComponent::getState -> {res:#x}");
    Ok(Some(write.take_buffer()))
}

/// controller が自分だけで持つ設定 (`IEditController::getState`)。無い (`kNotImplemented`、空) か、取れなければ `None`。
pub fn controller_state(controller: &ComPtr<IEditController>) -> Option<Vec<u8>> {
    let write = ComWrapper::new(Vst3WriteStream::new());
    let stream = write.to_com_ptr::<IBStream>()?;
    let res = unsafe { controller.getState(stream.as_ptr()) };
    if res != kResultOk {
        if res != kNotImplemented {
            tracing::warn!(res = format!("{res:#x}"), "IEditController::getState non-OK (画面側の設定は保存しない)");
        }
        return None;
    }
    Some(write.take_buffer()).filter(|bytes| !bytes.is_empty())
}

/// [`controller_state`] の逆 (`IEditController::setState`)。`IEditController::setComponentState` の後に呼ぶ。
pub fn restore_controller_state(controller: &ComPtr<IEditController>, bytes: &[u8]) {
    let Some(stream) = ComWrapper::new(Vst3ReadStream::new(bytes)).to_com_ptr::<IBStream>() else { return };
    let res = unsafe { controller.setState(stream.as_ptr()) };
    if res != kResultOk && res != kNotImplemented {
        tracing::warn!(res = format!("{res:#x}"), "IEditController::setState non-OK (continuing)");
    }
}

// --- Write stream ----------------------------------------------------------

pub struct Vst3WriteStream {
    inner: UnsafeCell<WriteInner>,
}

struct WriteInner {
    buf: Vec<u8>,
    pos: usize,
}

// SAFETY: VST3 host state calls are serialised on the plugin-main thread
// (see `Vst3Plugin::state_save`). No other thread touches these cells.
unsafe impl Send for Vst3WriteStream {}
unsafe impl Sync for Vst3WriteStream {}

impl Vst3WriteStream {
    pub fn new() -> Self {
        Self {
            inner: UnsafeCell::new(WriteInner {
                buf: Vec::new(),
                pos: 0,
            }),
        }
    }

    pub fn take_buffer(&self) -> Vec<u8> {
        let inner = unsafe { &mut *self.inner.get() };
        std::mem::take(&mut inner.buf)
    }
}

impl Class for Vst3WriteStream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Vst3WriteStream {
    unsafe fn read(
        &self,
        _buffer: *mut c_void,
        _num_bytes: int32,
        num_bytes_read: *mut int32,
    ) -> tresult {
        // Write-only stream: reads are always an error.
        if !num_bytes_read.is_null() {
            *num_bytes_read = 0;
        }
        kInvalidArgument
    }

    unsafe fn write(
        &self,
        buffer: *mut c_void,
        num_bytes: int32,
        num_bytes_written: *mut int32,
    ) -> tresult {
        if buffer.is_null() || num_bytes < 0 {
            if !num_bytes_written.is_null() {
                *num_bytes_written = 0;
            }
            return kInvalidArgument;
        }
        let n = num_bytes as usize;
        let inner = &mut *self.inner.get();
        // pos + n は理論上 usize オーバーフロー可能 (n ≤ i32::MAX を繰り返すと
        // 2GB stream で破綻)。checked_add で防御。
        let Some(end) = inner.pos.checked_add(n) else {
            if !num_bytes_written.is_null() {
                *num_bytes_written = 0;
            }
            return kInvalidArgument;
        };
        if end > inner.buf.len() {
            inner.buf.resize(end, 0);
        }
        let src = std::slice::from_raw_parts(buffer as *const u8, n);
        inner.buf[inner.pos..end].copy_from_slice(src);
        inner.pos = end;
        if !num_bytes_written.is_null() {
            *num_bytes_written = num_bytes;
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let inner = &mut *self.inner.get();
        let len = inner.buf.len() as i64;
        let new_pos = if mode == crate::vst3_enums::SEEK_SET {
            pos
        } else if mode == crate::vst3_enums::SEEK_CUR {
            inner.pos as i64 + pos
        } else if mode == crate::vst3_enums::SEEK_END {
            len + pos
        } else {
            return kInvalidArgument;
        };
        if new_pos < 0 {
            return kInvalidArgument;
        }
        inner.pos = new_pos as usize;
        if !result.is_null() {
            *result = new_pos;
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        let inner = &*self.inner.get();
        *pos = inner.pos as i64;
        kResultOk
    }
}

// --- Read stream -----------------------------------------------------------

pub struct Vst3ReadStream {
    data: Vec<u8>,
    pos: UnsafeCell<usize>,
}

// SAFETY: state_load is plugin-main only; `pos` is never touched from
// another thread.
unsafe impl Send for Vst3ReadStream {}
unsafe impl Sync for Vst3ReadStream {}

impl Vst3ReadStream {
    pub fn new(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            pos: UnsafeCell::new(0),
        }
    }
}

impl Class for Vst3ReadStream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Vst3ReadStream {
    unsafe fn read(
        &self,
        buffer: *mut c_void,
        num_bytes: int32,
        num_bytes_read: *mut int32,
    ) -> tresult {
        if buffer.is_null() || num_bytes < 0 {
            if !num_bytes_read.is_null() {
                *num_bytes_read = 0;
            }
            return kInvalidArgument;
        }
        let pos = &mut *self.pos.get();
        let want = num_bytes as usize;
        let remaining = self.data.len().saturating_sub(*pos);
        let n = want.min(remaining);
        if n > 0 {
            std::ptr::copy_nonoverlapping(
                self.data.as_ptr().add(*pos),
                buffer as *mut u8,
                n,
            );
            *pos += n;
        }
        if !num_bytes_read.is_null() {
            *num_bytes_read = n as i32;
        }
        kResultOk
    }

    unsafe fn write(
        &self,
        _buffer: *mut c_void,
        _num_bytes: int32,
        num_bytes_written: *mut int32,
    ) -> tresult {
        if !num_bytes_written.is_null() {
            *num_bytes_written = 0;
        }
        kInvalidArgument
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let self_pos = &mut *self.pos.get();
        let len = self.data.len() as i64;
        let new_pos = if mode == crate::vst3_enums::SEEK_SET {
            pos
        } else if mode == crate::vst3_enums::SEEK_CUR {
            *self_pos as i64 + pos
        } else if mode == crate::vst3_enums::SEEK_END {
            len + pos
        } else {
            return kInvalidArgument;
        };
        if new_pos < 0 {
            return kInvalidArgument;
        }
        *self_pos = new_pos as usize;
        if !result.is_null() {
            *result = new_pos;
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        let self_pos = &*self.pos.get();
        *pos = *self_pos as i64;
        kResultOk
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vst3::Steinberg::Vst::{BusDirection, BusInfo, IoMode, MediaType, RoutingInfo};
    use vst3::Steinberg::{FUnknown, IPluginBaseTrait, TBool, TUID, kInternalError, kResultFalse};

    /// `getState` が途中まで書いて `.0` を返す component。
    struct Component(tresult);

    impl Class for Component {
        type Interfaces = (IComponent,);
    }

    impl IPluginBaseTrait for Component {
        unsafe fn initialize(&self, _: *mut FUnknown) -> tresult {
            kResultOk
        }
        unsafe fn terminate(&self) -> tresult {
            kResultOk
        }
    }

    impl IComponentTrait for Component {
        unsafe fn getControllerClassId(&self, _: *mut TUID) -> tresult {
            kNotImplemented
        }
        unsafe fn setIoMode(&self, _: IoMode) -> tresult {
            kNotImplemented
        }
        unsafe fn getBusCount(&self, _: MediaType, _: BusDirection) -> int32 {
            0
        }
        unsafe fn getBusInfo(&self, _: MediaType, _: BusDirection, _: int32, _: *mut BusInfo) -> tresult {
            kNotImplemented
        }
        unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult {
            kNotImplemented
        }
        unsafe fn activateBus(&self, _: MediaType, _: BusDirection, _: int32, _: TBool) -> tresult {
            kNotImplemented
        }
        unsafe fn setActive(&self, _: TBool) -> tresult {
            kResultOk
        }
        unsafe fn setState(&self, _: *mut IBStream) -> tresult {
            kResultOk
        }
        unsafe fn getState(&self, state: *mut IBStream) -> tresult {
            let stream = vst3::ComRef::from_raw(state).unwrap();
            let mut data = *b"abc";
            assert_eq!(stream.write(data.as_mut_ptr().cast(), 3, std::ptr::null_mut()), kResultOk);
            self.0
        }
    }

    /// 読み出しの失敗は「設定なし」ではない (曲に保存済みの設定を空で上書きしない)。
    #[test]
    fn a_failed_get_state_is_an_error_not_an_empty_state() {
        let state = |res| component_state(&ComWrapper::new(Component(res)).to_com_ptr::<IComponent>().unwrap());
        assert_eq!(state(kResultOk).unwrap().as_deref(), Some(&b"abc"[..]));
        assert_eq!(state(kNotImplemented).unwrap(), None);
        for res in [kInternalError, kResultFalse, kInvalidArgument] {
            assert!(state(res).is_err(), "{res:#x}");
        }
    }
}
