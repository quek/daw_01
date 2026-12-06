//! ホストがプラグイン (と UI) へ渡す LV2 feature (`LV2_Feature` の配列) と、その中身の持ち主。
//!
//! 一次情報 (LV2 1.18 の header / ttl): `urid.h`、`options.h` + `buf-size.ttl` (block 長の option)、`log.h`、
//! `worker.h`、`state.meta.ttl` (`state:loadDefaultState`)、`lv2core.ttl` (`lv2:isLive` / `lv2:inPlaceBroken`)。
//! jalv が渡す一揃い (`jalv.c` の features) に揃える。
//!
//! 配列は 2 つ: instantiate に渡すもの ([`HostFeatures::as_ptr`]) と、main thread から呼ぶ state の保存 / 復元に
//! 渡すもの ([`HostFeatures::main_thread_ptr`])。違いは `worker:schedule` だけで、後者は同期版
//! (`worker.meta.ttl`: 「Hosts MAY pass this feature to other functions … the plugin MAY use it to schedule work in
//! the calling context」— 非同期版の ring は `run()` だけが積む SPSC なので、main thread から積ませない)。
//!
//! [`HostFeatures`] は `Box` に入れてアドレスを固定する — `LV2_Feature::data` はその中のフィールドを指し、
//! プラグインは instantiate で受け取ったポインタをインスタンスの寿命の間握る。**インスタンスより後に drop する**
//! (`super::plugin::Instance` のフィールド順)。

use std::ffi::{CStr, VaList, c_char, c_int, c_void};

use lv2_sys::{LV2_Feature, LV2_Options_Option, LV2_URID};

use crate::plugin_instance::LoadAudioFormat;

use super::worker::Worker;
use super::world::Lv2World;

/// このホストが満たす feature の URI。プラグインの `lv2:requiredFeature` がここに無ければ読まない
/// (lv2.h `instantiate`: 「hosts MUST NOT use this as a discovery mechanism … do not attempt to instantiate
/// unsupported plugins at all」)。
pub const SUPPORTED: &[&[u8]] = &[
    lv2_sys::LV2_URID__map,
    lv2_sys::LV2_URID__unmap,
    lv2_sys::LV2_OPTIONS__options,
    lv2_sys::LV2_BUF_SIZE__boundedBlockLength,
    lv2_sys::LV2_LOG__log,
    lv2_sys::LV2_WORKER__schedule,
    // 既定の状態を instantiate の直後に入れる (`super::plugin::Lv2Plugin::load_default_state`)。
    lv2_sys::LV2_STATE__loadDefaultState,
    lv2_sys::LV2_CORE__isLive,
    // 入力と出力に同じ buffer を繋がない (ポートごとに別の buffer) — 満たしている。
    lv2_sys::LV2_CORE__inPlaceBroken,
    // プラグイン側の性質 (hard RT で動ける) を宣言するだけ。ホストに求めるものは無い。
    lv2_sys::LV2_CORE__hardRTCapable,
];

/// `uri` (NUL 終端なし) が `list` (NUL 終端の URI 定数の列) にあるか。
pub fn uri_in(list: &[&[u8]], uri: &str) -> bool {
    list.iter().any(|s| s.strip_suffix(b"\0") == Some(uri.as_bytes()))
}

/// `LV2_Feature` 1 つ (`uri` は NUL 終端の `'static` な定数)。
pub fn feature(uri: &'static [u8], data: *mut c_void) -> LV2_Feature {
    LV2_Feature { URI: uri.as_ptr().cast::<c_char>(), data }
}

/// `LV2_Options_Option` 1 つ (instance の option。`value` は option の配列より長く生きる場所を指す)。
pub fn option<T>(key: LV2_URID, type_: LV2_URID, value: *const T) -> LV2_Options_Option {
    LV2_Options_Option {
        context: lv2_sys::LV2_Options_Context_LV2_OPTIONS_INSTANCE,
        subject: 0,
        key,
        size: u32::try_from(std::mem::size_of::<T>()).unwrap_or(0),
        type_,
        value: value.cast(),
    }
}

/// `options.h`: option の配列の終わり (key = 0 / value = NULL)。
pub const OPTIONS_END: LV2_Options_Option =
    LV2_Options_Option { context: 0, subject: 0, key: 0, size: 0, type_: 0, value: std::ptr::null() };

/// feature の配列から、NULL 終端のポインタの配列を作る (`features` が動かない間だけ有効)。
pub fn null_terminated(features: &[LV2_Feature]) -> Vec<*const LV2_Feature> {
    features.iter().map(std::ptr::from_ref).chain(std::iter::once(std::ptr::null())).collect()
}

/// log の handle が指す先。どのプラグインの log かを名乗るためと、log の種別の URID。
struct LogCtx {
    plugin: String,
    error: LV2_URID,
    warning: LV2_URID,
    trace: LV2_URID,
}

/// 1 インスタンスに渡す feature の一揃い。option の値もここに持つ (option はそのアドレスを指す)。
pub struct HostFeatures {
    sample_rate: f32,
    min_block: i32,
    max_block: i32,
    sequence_size: i32,
    options: Vec<LV2_Options_Option>,
    log_ctx: LogCtx,
    log: LogFeature,
    features: Vec<LV2_Feature>,
    ptrs: Vec<*const LV2_Feature>,
    main_features: Vec<LV2_Feature>,
    main_ptrs: Vec<*const LV2_Feature>,
}

// SAFETY: 中身は plain data と、自分自身 / world の URID map / worker を指すポインタだけ。プラグインは任意の
// スレッドから map / log を呼ぶが、それぞれ Mutex で守るか読むだけ。
unsafe impl Send for HostFeatures {}

impl HostFeatures {
    /// `sequence_size` は atom ポートの容量の最大 (`buf-size:sequenceSize`)。`worker` は worker を使うプラグインの
    /// ときだけ (`worker:schedule` を渡す)。`worker` は返した値より長く生かす。
    pub fn new(
        world: &Lv2World,
        plugin: &str,
        format: LoadAudioFormat,
        sequence_size: usize,
        worker: Option<&Worker>,
    ) -> Box<Self> {
        let urid = world.urid();
        #[allow(clippy::cast_possible_truncation)]
        let mut f = Box::new(Self {
            sample_rate: format.sample_rate as f32,
            // daw_01 は 1 buffer を max_frames 以下の任意の長さで回す (`boundedBlockLength`)。
            min_block: 0,
            max_block: i32::try_from(format.max_frames).unwrap_or(i32::MAX),
            sequence_size: i32::try_from(sequence_size).unwrap_or(i32::MAX),
            options: Vec::new(),
            log_ctx: LogCtx {
                plugin: plugin.to_string(),
                error: urid.map_bytes(lv2_sys::LV2_LOG__Error),
                warning: urid.map_bytes(lv2_sys::LV2_LOG__Warning),
                trace: urid.map_bytes(lv2_sys::LV2_LOG__Trace),
            },
            log: LogFeature { handle: std::ptr::null_mut(), printf: log_printf, vprintf: log_vprintf },
            features: Vec::new(),
            ptrs: Vec::new(),
            main_features: Vec::new(),
            main_ptrs: Vec::new(),
        });
        let (float, int) = (world.urids.atom_float, world.urids.atom_int);
        let key = |k: &[u8]| urid.map_bytes(k);
        f.options = vec![
            option(key(lv2_sys::LV2_PARAMETERS__sampleRate), float, &raw const f.sample_rate),
            option(key(lv2_sys::LV2_BUF_SIZE__minBlockLength), int, &raw const f.min_block),
            option(key(lv2_sys::LV2_BUF_SIZE__maxBlockLength), int, &raw const f.max_block),
            option(key(lv2_sys::LV2_BUF_SIZE__nominalBlockLength), int, &raw const f.max_block),
            option(key(lv2_sys::LV2_BUF_SIZE__sequenceSize), int, &raw const f.sequence_size),
            OPTIONS_END,
        ];
        f.log.handle = (&raw const f.log_ctx).cast_mut().cast::<c_void>();
        let common = [
            feature(lv2_sys::LV2_URID__map, urid.map_ptr().cast()),
            feature(lv2_sys::LV2_URID__unmap, urid.unmap_ptr().cast()),
            feature(lv2_sys::LV2_OPTIONS__options, f.options.as_mut_ptr().cast()),
            feature(lv2_sys::LV2_BUF_SIZE__boundedBlockLength, std::ptr::null_mut()),
            feature(lv2_sys::LV2_LOG__log, f.log_ptr()),
            // data は無い (`state.h` `LV2_STATE__loadDefaultState`)。jalv も渡す。
            feature(lv2_sys::LV2_STATE__loadDefaultState, std::ptr::null_mut()),
            feature(lv2_sys::LV2_CORE__isLive, std::ptr::null_mut()),
        ];
        f.features = common.to_vec();
        f.main_features = common.to_vec();
        if let Some(w) = worker {
            f.features.push(feature(lv2_sys::LV2_WORKER__schedule, w.schedule_feature()));
            f.main_features.push(feature(lv2_sys::LV2_WORKER__schedule, w.sync_schedule_feature()));
        }
        f.ptrs = null_terminated(&f.features);
        f.main_ptrs = null_terminated(&f.main_features);
        f
    }

    /// `instantiate` に渡す NULL 終端の配列。
    pub fn as_ptr(&self) -> *const *const LV2_Feature {
        self.ptrs.as_ptr()
    }

    /// main thread から呼ぶ state の保存 / 復元 (`lilv_state_new_from_instance` / `lilv_state_restore`) に渡す
    /// NULL 終端の配列 (module doc)。
    pub fn main_thread_ptr(&self) -> *const *const LV2_Feature {
        self.main_ptrs.as_ptr()
    }

    /// `log:log` の data (UI にも同じ log を渡す — `super::ui`)。
    pub fn log_ptr(&self) -> *mut c_void {
        (&raw const self.log).cast_mut().cast()
    }
}

/// `log.h` の `LV2_Log_Log` と同じ並び (handle / printf / vprintf)。`lv2-sys` の定義は `vprintf` の引数を x86_64 の
/// `__va_list_tag` の生ポインタで書いているので、`std::ffi::VaList` で受ける自前の型を置く。C の可変長引数と
/// `va_list` 引数のどちらとも ABI が合うことは 2026-12-06 に確かめた (C から `printf` と、`va_start` した `va_list` を
/// 渡す `vprintf` を呼び、`%d %s %.3f %ld %u %c %e` の整形が一致)。
#[repr(C)]
struct LogFeature {
    handle: *mut c_void,
    printf: unsafe extern "C" fn(*mut c_void, LV2_URID, *const c_char, ...) -> c_int,
    vprintf: unsafe extern "C" fn(*mut c_void, LV2_URID, *const c_char, VaList<'_>) -> c_int,
}

unsafe extern "C" {
    fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, ap: VaList<'_>) -> c_int;
}

/// `LV2_Log_Log::printf`。
unsafe extern "C" fn log_printf(handle: *mut c_void, type_: LV2_URID, fmt: *const c_char, args: ...) -> c_int {
    unsafe { log_vprintf(handle, type_, fmt, args) }
}

/// `LV2_Log_Log::vprintf`。audio thread (`run()` の中) からの log は捨てる (`log.h`: audio thread から呼んでよいのは
/// Trace だけで、tracing は I/O をするので RT では書けない)。整形は stack の固定長 buffer (確保しない)。
unsafe extern "C" fn log_vprintf(handle: *mut c_void, type_: LV2_URID, fmt: *const c_char, ap: VaList<'_>) -> c_int {
    if handle.is_null() || fmt.is_null() || crate::audio_thread::is_audio_thread() {
        return 0;
    }
    let mut buf = [0 as c_char; 1024];
    let n = unsafe { vsnprintf(buf.as_mut_ptr(), buf.len(), fmt, ap) };
    if n < 0 {
        return n;
    }
    let ctx = unsafe { &*handle.cast::<LogCtx>() };
    let text = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
    let text = text.trim_end();
    if type_ == ctx.error {
        tracing::error!(target: "lv2", plugin = %ctx.plugin, "{text}");
    } else if type_ == ctx.warning {
        tracing::warn!(target: "lv2", plugin = %ctx.plugin, "{text}");
    } else if type_ == ctx.trace {
        tracing::trace!(target: "lv2", plugin = %ctx.plugin, "{text}");
    } else {
        tracing::info!(target: "lv2", plugin = %ctx.plugin, "{text}");
    }
    n
}
