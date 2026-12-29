//! daw-ui-core — Hybrid 即時モード GUI API。
//!
//! 公開する中心型:
//! - `Ui<'a>`: 1フレームの間 `&'a Model` を借りて UI を構築するコンテキスト
//! - `Edit<'a>`: ユーザ操作から発生したエディット (apply はアプリ側責務)
//! - `HeavyCtx`: ピアノロール等の巨大ビュー向け retained-mode 風キャッシュ脱出口
//!
//! 設計上の不変条件:
//! - ユーザ Model 型に `Clone`/`PartialEq`/`Hash`/`Default` を要求しない
//! - メッセージ型は導入しない (Edit は enum + `Box<dyn FnOnce>`)
//! - derive マクロは禁止 (Lens 不要、ユーザは手書きクロージャでアクセサを書く)

mod caret_stops;
pub mod click;
pub mod clipboard;
pub mod color;
mod double_click;
pub use double_click::DOUBLE_CLICK_INTERVAL;
pub mod drag_drop;
pub mod edit;
pub mod floating;
pub mod hit_clip;
pub mod id;
pub mod input;
pub mod key_grab;
pub mod layout;
pub mod polyline;
pub mod popup;
pub mod scenegraph;
pub mod shortcut;
mod text_edit;
pub mod text_metrics;
pub mod theme;
pub mod ui;
pub mod viewport;
pub mod visible_rows;
pub mod wheel;
pub mod widgets;

pub use click::{ClickState, NearestHit};
#[cfg(feature = "clipboard")]
pub use clipboard::ArboardClipboard;
pub use clipboard::{ClipboardProvider, NoopClipboard};
pub use drag_drop::DragPayload;
pub use edit::Edit;
pub use id::WidgetId;
pub use widgets::WidgetState;
pub use shortcut::{Shortcut, ShortcutMap, ShortcutParseError};
pub use input::{DroppedFiles, FrameInput, ImeEvent, InputAccumulator, LINE_HEIGHT_PX, PointerFrame};
pub use key_grab::GrabbedKey;
pub use widgets::drag_in_rect::{DragInfo, DragKind};
pub use widgets::drag_rect::DragRect;
pub use layout::{FlexDirection, Gap, LayoutPass, NodeId, Padding};
pub use scenegraph::{CachedCommands, SceneNode, Scenegraph, hash_inputs};
pub use daw_ui_platform::CursorIcon;
// r.md #71 (プラグインのコピー / 移動): `DragPayload.modifiers` /
// `ReorderableListResponse.clicked_modifiers` を public フィールドに出す以上、
// caller が型名を書けるように再 export する (従来は `input.rs` の private な
// `use` でしか取り込んでおらず、外から名前が付けられなかった)。
pub use daw_ui_platform::Modifiers;
pub use daw_ui_renderer::{available_font_families, Color, TextureHandle, TexturedQuad};
pub use theme::{Palette, WaveformInk, contrast_ratio};
pub use ui::{FrameStats, Ui, UiHost};
pub use viewport::ViewportState1D;
pub use widgets::goniometer::{CorrelationStyle, GoniometerStyle};
pub use widgets::channel_fader_meter::METER_GAP as FADER_METER_GAP;
pub use widgets::level_meter::{LevelMeterStyle, MeterBallistic, MeterScale, stereo_bar_width};
pub use widgets::loudness_graph::LoudnessGraphStyle;
pub use widgets::loudness_meter::{LoudnessMeterStyle, loudness_meter_label_w};
pub use widgets::needle_meter::{NeedleMeterStyle, NeedleScale};
pub use widgets::oscilloscope::{OscilloscopeStyle, ScopeColumn};
pub use widgets::slider::{SliderResponse, SliderStyle, slider_track};
pub use widgets::spectrum::SpectrumStyle;
pub use widgets::scroll_area::SCROLLBAR_W;
pub use widgets::split_view::Orientation;
pub use widgets::resize_handle::ResizeDrag;
pub use widgets::tab_view::TAB_BAR_H;
pub use widgets::automation::{AutomationCurveResponse, AutomationCurveStyle};
pub use widgets::modulator_editor::{MsegAction, MsegEditorStyle, MsegNode};
pub use widgets::channel_fader_meter::ChannelFaderMeterResponse;
pub use widgets::checkbox::CheckboxResponse;
pub use widgets::color_picker::{ColorPickerResponse, ColorPickerStyle};
pub use widgets::fader::FaderResponse;
pub use widgets::heavy::HeavyCtx;
pub use widgets::list_view::{ListViewResponse, ListViewStyle, reveal_offset};
pub use widgets::menu::MenuItemSpec;
pub use widgets::modal::ModalStyle;
pub use widgets::knob::{KnobResponse, KnobStyle};
pub use widgets::drag_list::{DragListResponse, DragListRow, DragListSlot, DragListStyle};
pub use widgets::reorderable_list::{
    ReorderableListEditRequest, ReorderableListResponse, ReorderableListStyle,
};
pub use widgets::scrubable_number::{
    ModEdit, ModEntry, Modulation, ScrubCurve, ScrubableNumberFormat, ScrubableNumberResponse,
    ScrubableNumberStyle,
};
pub use widgets::button::ButtonTextAlign;
pub use widgets::text_input::{LineOfText, LineStep, TextInputResponse, TextInputStyle, text_input_wid};
pub use widgets::toggle_button::{
    IndicatorButtonResponse, ToggleButtonResponse, ToggleButtonStyle,
};
pub use widgets::xy_point::{XyAxes, XyPointResponse, XyPointStyle};
pub use widgets::waveform::{
    ChannelLayout, SampleSlices, WaveformHit, WaveformLod, WaveformRenderMode, WaveformResponse,
    WaveformSegment, WaveformSource, WaveformStyle, WaveformView,
};
