//! VST3 の enum の定数を、SDK の API が受け渡す typedef (`int32`) の値にそろえたもの。
//!
//! bindgen は C++ の enum の基底型を MSVC では `int` (`i32`)・gcc / clang では `unsigned int` (`u32`) にする
//! (`vst3::support::DefaultEnumType`)。一方 SDK の API と構造体は enum ではなく typedef の `int32`
//! (`MediaType` / `BusDirection` / `BusType` / `ProcessSetup::processMode` / `IBStream::seek` の `mode` …) で
//! 受け渡すので、enum の定数をそのまま渡すと Linux で型が合わない。値はどれも小さい非負数で、どちらの基底型でも
//! 同じ値になる。

use vst3::Steinberg::IBStream_::IStreamSeekMode_;
use vst3::Steinberg::Vst::Event_::EventTypes_;
use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_;
use vst3::Steinberg::Vst::{
    BusDirection, BusDirections_, BusType, BusTypes_, MediaType, MediaTypes_, ProcessModes_, SymbolicSampleSizes_,
};
use vst3::Steinberg::{int32, uint32};

pub const AUDIO: MediaType = MediaTypes_::kAudio as MediaType;
pub const EVENT: MediaType = MediaTypes_::kEvent as MediaType;

pub const INPUT: BusDirection = BusDirections_::kInput as BusDirection;
pub const OUTPUT: BusDirection = BusDirections_::kOutput as BusDirection;

pub const BUS_AUX: BusType = BusTypes_::kAux as BusType;

/// `ProcessSetup::processMode` / `ProcessData::processMode`。
pub const PROCESS_REALTIME: int32 = ProcessModes_::kRealtime as int32;
pub const PROCESS_OFFLINE: int32 = ProcessModes_::kOffline as int32;

/// `ProcessSetup::symbolicSampleSize` / `ProcessData::symbolicSampleSize`。
pub const SAMPLE_32: int32 = SymbolicSampleSizes_::kSample32 as int32;

/// `ProcessContext::state` (`uint32` の bit 集合)。
pub const CTX_PLAYING: uint32 = StatesAndFlags_::kPlaying as uint32;
pub const CTX_CYCLE_ACTIVE: uint32 = StatesAndFlags_::kCycleActive as uint32;
pub const CTX_TEMPO_VALID: uint32 = StatesAndFlags_::kTempoValid as uint32;
pub const CTX_TIME_SIG_VALID: uint32 = StatesAndFlags_::kTimeSigValid as uint32;
pub const CTX_PROJECT_TIME_MUSIC_VALID: uint32 = StatesAndFlags_::kProjectTimeMusicValid as uint32;
pub const CTX_BAR_POSITION_VALID: uint32 = StatesAndFlags_::kBarPositionValid as uint32;
pub const CTX_CYCLE_VALID: uint32 = StatesAndFlags_::kCycleValid as uint32;
pub const CTX_CONT_TIME_VALID: uint32 = StatesAndFlags_::kContTimeValid as uint32;

/// `Event::type` (`uint16`) と比べる値 (u32 へ広げて比べる)。
pub const EVENT_NOTE_ON: uint32 = EventTypes_::kNoteOnEvent as uint32;
pub const EVENT_NOTE_OFF: uint32 = EventTypes_::kNoteOffEvent as uint32;

/// `IBStream::seek` の `mode`。
pub const SEEK_SET: int32 = IStreamSeekMode_::kIBSeekSet as int32;
pub const SEEK_CUR: int32 = IStreamSeekMode_::kIBSeekCur as int32;
pub const SEEK_END: int32 = IStreamSeekMode_::kIBSeekEnd as int32;

/// `IPlugView::attached` に渡す窓の種類 (`iplugview.h`: `kPlatformTypeHWND` = HWND /
/// `kPlatformTypeX11EmbedWindowID` = X11 の Window id)。エディタ窓は daw_plugin_host が作る top-level
/// (`crate::editor_window`)。
#[cfg(windows)]
pub const PLATFORM_TYPE: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeHWND;
#[cfg(target_os = "linux")]
pub const PLATFORM_TYPE: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeX11EmbedWindowID;
