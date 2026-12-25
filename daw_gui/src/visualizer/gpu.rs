//! 抽象図形を GPU で描く (`docs/plan_vis_figures.md` §5)。`VideoFxEngine` が 1 つ持ち、preview / 書き出しの共通の合成
//! 経路 (`group_compose::composite_and_place`) から呼ばれる。
//!
//! 性能: 絵は device ごとに 1 枚持ち続け、**描く中身 (`FigureFrame` の `Arc`) か大きさが変わったときだけ**描き直す。
//! 画面の更新は映像の fps より多い (60〜144 Hz) ので、同じ絵を何度も描かない。

use std::collections::HashMap;
use std::sync::Arc;

use common::video_fx::VisualizerKind;
use daw_ui_renderer::TextureHandle;

use super::figure::{FigureFrame, Stroke, UNIFORM_FLOATS};
use crate::video_fx::VideoFxRenderer;

const COMMON: &str = include_str!("shaders/common.wgsl");
const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// 描く長辺の上限 (Transform で拡大した合成キャンバスは 8K になりうる。光の図形は引き伸ばしても荒れない)。
const MAX_SIDE: u32 = 2_560;
/// この数のフレーム続けて使われなければ捨てる。
const MAX_IDLE: u32 = 120;

/// 図形の描き方。
fn field_shader(kind: VisualizerKind) -> Option<&'static str> {
    Some(match kind {
        VisualizerKind::Orb => include_str!("shaders/orb.wgsl"),
        VisualizerKind::Ripples => include_str!("shaders/ripples.wgsl"),
        VisualizerKind::Terrain => include_str!("shaders/terrain.wgsl"),
        VisualizerKind::Flow => include_str!("shaders/flow.wgsl"),
        _ => return None,
    })
}

/// 描く解像度の割合。滑らかな面だけの絵は、下げて引き伸ばしても見分けが付かない。
fn resolution_scale(kind: VisualizerKind) -> f32 {
    if kind == VisualizerKind::Flow { 0.5 } else { 1.0 }
}

/// `(w, h)` の場所へ置く `kind` の絵を描く大きさ。
#[must_use]
pub fn render_size(kind: VisualizerKind, (w, h): (u32, u32)) -> (u32, u32) {
    let side = w.max(h).max(1) as f32;
    let k = resolution_scale(kind).min(MAX_SIDE as f32 / side);
    let px = |v: u32| ((v as f32 * k).round() as u32).max(1);
    (px(w), px(h))
}

struct Shared {
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    /// 加算の面を読む側の layout (uniform + hdr)。
    resolve_layout: wgpu::BindGroupLayout,
    strokes: wgpu::RenderPipeline,
    resolve: Option<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    fields: HashMap<VisualizerKind, (wgpu::TextureFormat, wgpu::RenderPipeline)>,
    /// 線を加算する面 (大きさ → 面)。1 つの図形を描き終えてから次を描くので、同じ大きさの
    /// 図形どうしで使い回す。
    hdr: HashMap<(u32, u32), wgpu::TextureView>, // arch-lint: allow-positional-key
}

struct Shown {
    frame: Arc<FigureFrame>,
    size: (u32, u32),
    handle: TextureHandle,
    view: wgpu::TextureView,
    idle: u32,
}

#[derive(Default)]
pub struct FigureGpu {
    shared: Option<Shared>,
    /// device id → いま出している絵。
    shown: HashMap<u64, Shown>,
}

impl FigureGpu {
    /// `frame` を `place` (置く場所の px) に合う大きさで描いた texture。GPU 消失中は `None`。
    pub fn draw<R: VideoFxRenderer>(&mut self, r: &mut R, device_id: u64, frame: &Arc<FigureFrame>, place: (u32, u32)) -> Option<TextureHandle> {
        let size = render_size(frame.kind, place);
        let format = r.fx_format();
        if let Some(s) = self.shown.get_mut(&device_id)
            && s.size == size
        {
            s.idle = 0;
            if Arc::ptr_eq(&s.frame, frame) {
                return Some(s.handle);
            }
        }
        let (device, queue) = (r.fx_device()?.clone(), r.fx_queue()?.clone());
        if self.shown.get(&device_id).is_none_or(|s| s.size != size) {
            let (handle, view) = r.fx_create_render_target(size.0, size.1, format)?;
            let new = Shown { frame: Arc::clone(frame), size, handle, view, idle: 0 };
            if let Some(old) = self.shown.insert(device_id, new) {
                r.fx_destroy_texture(old.handle);
            }
        }
        let shared = self.shared.get_or_insert_with(|| Shared::new(&device));
        let shown = self.shown.get_mut(&device_id)?;
        shown.frame = Arc::clone(frame);
        shared.encode(&device, &queue, frame, size, format, &shown.view);
        Some(shown.handle)
    }

    /// フレームの区切り: 使われなくなった絵を捨てる。
    pub fn end_frame<R: VideoFxRenderer>(&mut self, r: &mut R) {
        self.shown.retain(|_, s| {
            s.idle += 1;
            let keep = s.idle <= MAX_IDLE;
            if !keep {
                r.fx_destroy_texture(s.handle);
            }
            keep
        });
        if let Some(shared) = &mut self.shared {
            // 窓の大きさを変えている間に、途中の大きさの面を溜めない。
            shared.hdr.retain(|size, _| self.shown.values().any(|s| s.size == *size && field_shader(s.frame.kind).is_none()));
        }
    }

    pub fn clear<R: VideoFxRenderer>(&mut self, r: &mut R) {
        for (_, s) in self.shown.drain() {
            r.fx_destroy_texture(s.handle);
        }
        self.shared = None;
    }
}

fn shader(device: &wgpu::Device, body: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("figure"),
        source: wgpu::ShaderSource::Wgsl(format!("{COMMON}\n{body}").into()),
    })
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    entries: (&str, &str),
    buffers: &[wgpu::VertexBufferLayout<'_>],
    target: wgpu::ColorTargetState,
) -> wgpu::RenderPipeline {
    let strip = !buffers.is_empty();
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("figure"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(entries.0),
            buffers,
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(entries.1),
            targets: &[Some(target)],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: if strip { wgpu::PrimitiveTopology::TriangleStrip } else { wgpu::PrimitiveTopology::TriangleList },
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn opaque(format: wgpu::TextureFormat) -> wgpu::ColorTargetState {
    wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL }
}

impl Shared {
    fn new(device: &wgpu::Device) -> Self {
        let uniform = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let hdr = wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let group = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("figure"), entries })
        };
        let (layout, resolve_layout) = (group(&[uniform]), group(&[uniform, hdr]));
        let pipeline_layout = pipeline_layout(device, &layout);
        let add = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let strokes = pipeline(
            device,
            &pipeline_layout,
            &shader(device, include_str!("shaders/strokes.wgsl")),
            ("vs_stroke", "fs_stroke"),
            &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Stroke>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x3, 2 => Float32x3],
            }],
            wgpu::ColorTargetState {
                format: HDR,
                blend: Some(wgpu::BlendState { color: add, alpha: add }),
                write_mask: wgpu::ColorWrites::COLOR,
            },
        );
        Self { layout, pipeline_layout, resolve_layout, strokes, resolve: None, fields: HashMap::new(), hdr: HashMap::new() }
    }

    fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &FigureFrame,
        size: (u32, u32),
        format: wgpu::TextureFormat,
        out: &wgpu::TextureView,
    ) {
        debug_assert_eq!(frame.uniform.len(), UNIFORM_FLOATS);
        let mut uniform = frame.uniform.clone();
        uniform[0] = size.0 as f32;
        uniform[1] = size.1 as f32;
        let buffer = filled_buffer(device, wgpu::BufferUsages::UNIFORM, uniform.iter().copied());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("figure") });
        if let Some(body) = field_shader(frame.kind) {
            if self.fields.get(&frame.kind).is_none_or(|(f, _)| *f != format) {
                let p = pipeline(device, &self.pipeline_layout, &shader(device, body), ("vs_full", "fs_main"), &[], opaque(format));
                self.fields.insert(frame.kind, (format, p));
            }
            let bind = bind_group(device, &self.layout, &buffer, None);
            draw(&mut encoder, out, &self.fields[&frame.kind].1, &bind, None);
        } else {
            if self.resolve.as_ref().is_none_or(|(f, _)| *f != format) {
                let layout = pipeline_layout(device, &self.resolve_layout);
                let module = shader(device, include_str!("shaders/strokes.wgsl"));
                self.resolve = Some((format, pipeline(device, &layout, &module, ("vs_full", "fs_resolve"), &[], opaque(format))));
            }
            let hdr = self.hdr.entry(size).or_insert_with(|| hdr_target(device, size));
            let (Some((_, resolve)), hdr) = (&self.resolve, &*hdr) else { return };
            let floats = frame.strokes.iter().flat_map(|s| {
                [s.a[0], s.a[1], s.b[0], s.b[1], s.sigma, s.halo, s.halo_gain, s.rgb[0], s.rgb[1], s.rgb[2]]
            });
            let count = u32::try_from(frame.strokes.len()).unwrap_or(0);
            let instances = (count > 0).then(|| filled_buffer(device, wgpu::BufferUsages::VERTEX, floats));
            let bind = bind_group(device, &self.layout, &buffer, None);
            draw(&mut encoder, hdr, &self.strokes, &bind, Some((instances.as_ref(), count)));
            let bind = bind_group(device, &self.resolve_layout, &buffer, Some(hdr));
            draw(&mut encoder, out, resolve, &bind, None);
        }
        queue.submit(std::iter::once(encoder.finish()));
    }
}

fn pipeline_layout(device: &wgpu::Device, group: &wgpu::BindGroupLayout) -> wgpu::PipelineLayout {
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("figure"),
        bind_group_layouts: &[Some(group)],
        immediate_size: 0,
    })
}

fn hdr_target(device: &wgpu::Device, (width, height): (u32, u32)) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("figure hdr"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, uniform: &wgpu::Buffer, hdr: Option<&wgpu::TextureView>) -> wgpu::BindGroup {
    let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }];
    entries.extend(hdr.map(|v| wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(v) }));
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("figure"), layout, entries: &entries })
}

/// 全画面の三角形 1 枚 (`strokes` = `None`) か、線分の列 (`(instance buffer, 本数)`) を `target` に描く。
fn draw(
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    bind: &wgpu::BindGroup,
    strokes: Option<(Option<&wgpu::Buffer>, u32)>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("figure"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind, &[]);
    match strokes {
        None => pass.draw(0..3, 0..1),
        Some((Some(buffer), count)) => {
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..count);
        }
        // 線が 1 本も無い: 面を消すだけ。
        Some((None, _)) => {}
    }
}

fn filled_buffer(device: &wgpu::Device, usage: wgpu::BufferUsages, floats: impl Iterator<Item = f32>) -> wgpu::Buffer {
    let bytes: Vec<u8> = floats.flat_map(f32::to_ne_bytes).collect();
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("figure"),
        size: bytes.len() as u64,
        usage,
        mapped_at_creation: true,
    });
    buffer.slice(..).get_mapped_range_mut().copy_from_slice(&bytes);
    buffer.unmap();
    buffer
}
