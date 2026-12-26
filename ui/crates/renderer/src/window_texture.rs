//! 他プロセスの窓の絵 (B, G, R, A の並び) を、UI に貼れる texture へ写す。
//!
//! 来たままの値を `raw` に置き、1 回の描画で `out` へ写す。間に描画を挟むのは、窓の絵のアルファが UI の描画
//! (straight alpha) と違うから: 不透明な窓は A が不定 (0 のことも多い)、透ける窓は乗算済み。乗算は sRGB の値のまま
//! 行われているので、割り戻しも sRGB の値で行う (`out` を UNORM の view で書く)。
//!
//! UI のスレッドとは別のスレッドで使う。submit は queue の順に並ぶので、UI が `out` を読む途中で中身が変わることは
//! ない。

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::dmabuf::DmabufImage;

const RAW: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
/// UI に貼る texture の形式。
pub const WINDOW_TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// 窓 1 枚の絵。
pub struct WindowTexture {
    raw: wgpu::Texture,
    out: wgpu::Texture,
    target: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    /// 縮めて貼るときに使う、半分ずつの絵 (書き先と、1 つ大きい絵)。
    halves: Vec<(wgpu::TextureView, wgpu::BindGroup)>,
    size: (u32, u32),
    /// 最後に写した絵のアルファが不定か。
    /// 絵とずれないよう、写す命令と読む命令は、これを握ったまま出す。
    opaque: Mutex<bool>,
}

/// [`WindowTexture`] の、来たままの値 (行は詰めてある)。[`WindowPainter::upload`] で同じ絵に戻る。
pub struct WindowPixels {
    pub size: (u32, u32),
    pub opaque: bool,
    pub bgra: Vec<u8>,
}

/// 1/4 まで縮めても細い線や文字がちらつかない段数。
const LEVELS: u32 = 3;

/// 絵を読み戻すのを待つ上限。
const READ_LIMIT: Duration = Duration::from_secs(5);

impl WindowTexture {
    fn kind(&self) -> MutexGuard<'_, bool> {
        self.opaque.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// UI に貼る texture ([`crate::Renderer::import_texture`] へ渡す)。
    #[must_use]
    pub fn texture(&self) -> &wgpu::Texture {
        &self.out
    }
}

/// 窓の絵を写す道具。
pub struct WindowPainter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    opaque: wgpu::RenderPipeline,
    premultiplied: wgpu::RenderPipeline,
    halve: wgpu::RenderPipeline,
}

impl WindowPainter {
    #[must_use]
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("window texture shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(include_str!("pipelines/unpremultiply.wgsl"), include_str!("window_texture.wgsl")).into(),
            ),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("window texture layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("window texture pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str, format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(format.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let (opaque, premultiplied) = (pipeline("fs_opaque", RAW), pipeline("fs_main", RAW));
        let halve = pipeline("fs_halve", WINDOW_TEXTURE_FORMAT);
        Self { device: device.clone(), queue: queue.clone(), layout, opaque, premultiplied, halve }
    }

    /// `width` × `height` の窓の置き場。大きすぎる (GPU の上限を超える) なら `None`。
    #[must_use]
    pub fn texture(&self, width: u32, height: u32) -> Option<WindowTexture> {
        let max = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max || height > max {
            return None;
        }
        let levels = LEVELS.min(width.min(height).ilog2() + 1);
        let make = |label, format, usage, view_formats, mip_level_count| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | usage,
                view_formats,
            })
        };
        // `RENDER_ATTACHMENT` は [`Self::copy`] が最初に塗るため。
        let raw_usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT;
        let raw = make("window raw", RAW, raw_usage, &[], 1);
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
        let out = make("window", WINDOW_TEXTURE_FORMAT, usage, &[RAW], levels);
        let level = |base_mip_level, format| {
            out.create_view(&wgpu::TextureViewDescriptor {
                format,
                base_mip_level,
                mip_level_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        };
        let read = |view: &wgpu::TextureView| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("window texture bg"),
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }],
            })
        };
        let target = level(0, Some(RAW));
        let raw_view = raw.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = read(&raw_view);
        let halves = (1..levels).map(|i| (level(i, None), read(&level(i - 1, None)))).collect();
        // wgpu は、書いた覚えの無い texture を最初に読む前にゼロで塗る。[`Self::copy`] の生のコピーは wgpu から
        // 見えないので、先に「書いた」ことにしておかないと消される。
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        drop(clear_pass(&mut encoder, &raw_view));
        self.queue.submit([encoder.finish()]);
        Some(WindowTexture { raw, out, target, bind_group, halves, size: (width, height), opaque: Mutex::new(false) })
    }

    /// CPU の絵を写す。`rows` は `stride` byte ごとの行。足りなければ何もしない。
    pub fn upload(&self, to: &WindowTexture, rows: &[u8], stride: u32, opaque: bool) {
        let (width, height) = to.size;
        let need = u64::from(stride) * u64::from(height - 1) + u64::from(width) * 4;
        if stride < width * 4 || (rows.len() as u64) < need {
            return;
        }
        let mut kind = to.kind();
        *kind = opaque;
        self.queue.write_texture(
            to.raw.as_image_copy(),
            rows,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
            to.raw.size(),
        );
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.record(&mut encoder, to, opaque);
        self.queue.submit([encoder.finish()]);
    }

    /// 最後に写した絵を読む (GPU が読み終えるまで待つ)。
    ///
    /// # Errors
    /// GPU 消失や map の失敗。
    pub fn read(&self, from: &WindowTexture) -> Result<WindowPixels, crate::RenderError> {
        let kind = from.kind();
        let (opaque, reading) = (*kind, crate::device::Readback::start(&self.device, &self.queue, &from.raw));
        drop(kind);
        let bgra = reading.wait_aside(&self.device, READ_LIMIT)?;
        Ok(WindowPixels { size: from.size, opaque, bgra })
    }

    /// 取り込んだ絵を写す。GPU が `from` を読み終えたら `done` を呼ぶ (`device.poll` / 次の submit の中で呼ばれる)。
    pub fn copy(&self, to: &WindowTexture, from: &DmabufImage, opaque: bool, done: impl FnOnce() + Send + 'static) {
        if from.size() != to.size {
            done();
            return;
        }
        let new = || self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        // wgpu の layout の遷移は、その encoder の先頭にまとめて積まれるとは限らないので、生のコピーとは分ける。
        let mut before = new();
        before.transition_resources(
            std::iter::empty(),
            std::iter::once(wgpu::wgt::TextureTransition {
                texture: &to.raw,
                selector: None,
                state: wgpu::TextureUses::COPY_DST,
            }),
        );
        let mut copy = new();
        from.record_copy(&mut copy, &to.raw);
        let mut after = new();
        self.record(&mut after, to, opaque);
        let mut kind = to.kind();
        *kind = opaque;
        self.queue.submit([before.finish(), copy.finish(), after.finish()]);
        drop(kind);
        self.queue.on_submitted_work_done(done);
    }

    fn record(&self, encoder: &mut wgpu::CommandEncoder, to: &WindowTexture, opaque: bool) {
        let mut pass = clear_pass(encoder, &to.target);
        pass.set_pipeline(if opaque { &self.opaque } else { &self.premultiplied });
        pass.set_bind_group(0, &to.bind_group, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        for (view, from) in &to.halves {
            let mut pass = clear_pass(encoder, view);
            pass.set_pipeline(&self.halve);
            pass.set_bind_group(0, from, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

/// 透明で塗ってから描き始める。
fn clear_pass<'e>(encoder: &'e mut wgpu::CommandEncoder, view: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("window texture"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}
