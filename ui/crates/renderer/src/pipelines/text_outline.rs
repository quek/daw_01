//! 文字の縁取りの下ごしらえ: 各画素から「いちばん近い文字の画素」を引ける texture を作る。
//!
//! 縁は「文字の輪郭からの距離が縁の太さ以内」の所に描く。周りの数点だけを見て太らせると、縁が太いほど
//! 角と曲線に段が出る。距離なら丸く、端も 1 画素のぼかしで滑らかになる。
//!
//! 距離は jump flooding で求める: 歩幅を縁の太さ以上の 2 の冪から半分ずつ縮めながら、近傍 9 点の候補から
//! 近い方を取る。pass 数は太さの対数で済む。最後の composite (`text_effect_composite.wgsl`) が、この texture から
//! 縁の濃さを出す。

use bytemuck::{Pod, Zeroable};

/// 詰め方は `text_outline_seed.wgsl`。composite の大きさは 4096 までなので、座標は 12 bit ずつに収まる。
const SEED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;

/// 取りうる歩幅 (2 の冪) の数。最大は 4096 の半分。
const STEPS: u32 = 12;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct JumpUniform {
    step: i32,
    pad: [i32; 3],
}

pub(super) struct OutlinePass {
    seed_pipeline: wgpu::RenderPipeline,
    jump_pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    /// 歩幅 `1 << k` の uniform。
    steps: Vec<wgpu::Buffer>,
    /// 「文字の画素は無い」1x1 (wgpu は 0 で初期化する)。縁の無い文字の composite にはこれを渡す。
    empty: wgpu::TextureView,
}

/// composite 側の layout でこの texture を受ける宣言。
pub(super) const SEED_BINDING: wgpu::BindingType = wgpu::BindingType::Texture {
    sample_type: wgpu::TextureSampleType::Uint,
    view_dimension: wgpu::TextureViewDimension::D2,
    multisampled: false,
};

impl OutlinePass {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("text_outline bgl"),
            entries: &[
                entry(0, wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                }),
                entry(1, SEED_BINDING),
                entry(2, wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                }),
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("text_outline shader"),
            source: wgpu::ShaderSource::Wgsl(concat!(include_str!("text_outline_seed.wgsl"), include_str!("text_outline.wgsl")).into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("text_outline pipeline layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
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
                    targets: &[Some(SEED_FORMAT.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let steps = (0..STEPS)
            .map(|k| {
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("text_outline step"),
                    size: std::mem::size_of::<JumpUniform>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&buffer, 0, bytemuck::bytes_of(&JumpUniform { step: 1 << k, pad: [0; 3] }));
                buffer
            })
            .collect();
        Self {
            seed_pipeline: pipeline("fs_seed"),
            jump_pipeline: pipeline("fs_jump"),
            bgl,
            steps,
            empty: seed_texture(device, 1, 1),
        }
    }

    /// `glyph` (不透明で焼いた文字の texture) から、`width_px` の縁に要る範囲を求める pass を積む。
    pub(super) fn run(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        glyph: &wgpu::TextureView,
        size: (u32, u32),
        width_px: f32,
    ) -> wgpu::TextureView {
        if width_px <= 0.0 {
            return self.empty.clone();
        }
        let mut src = seed_texture(device, size.0, size.1);
        let mut dst = seed_texture(device, size.0, size.1);
        self.pass(device, encoder, &self.seed_pipeline, [glyph, &self.empty], &src, 0);
        for k in jump_steps(width_px) {
            self.pass(device, encoder, &self.jump_pipeline, [glyph, &src], &dst, k);
            std::mem::swap(&mut src, &mut dst);
        }
        src
    }

    fn pass(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        [glyph, seeds]: [&wgpu::TextureView; 2],
        target: &wgpu::TextureView,
        step_log2: u32,
    ) {
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("text_outline bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(glyph) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(seeds) },
                wgpu::BindGroupEntry { binding: 2, resource: self.steps[step_log2 as usize].as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("text_outline pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            multiview_mask: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn seed_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("text_outline seeds"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SEED_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

/// 歩幅 (2 の対数) の列: 半分ずつ 1 まで。最後にもう 1 回 1 を足して候補の取りこぼしを拾うので、合計は最初の
/// 歩幅の 2 倍。これが縁の外側の端 (太さ + ぼかし 1 画素) に届くように始める。
fn jump_steps(width_px: f32) -> impl Iterator<Item = u32> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let reach = (width_px.min(4095.0).ceil() as u32 + 1).next_power_of_two();
    (0..reach.trailing_zeros()).rev().chain(std::iter::once(0))
}
