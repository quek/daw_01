//! 他プロセスの GPU の絵 (Linux の dmabuf) を Vulkan に取り込む。
//!
//! 取り込んだ image は wgpu の resource にせず、[`crate::window_texture`] が自前の texture へ 1 回コピーするだけに使う
//! (相手は同じ buffer に次の絵を描くので、直に sample すると描きかけが見える)。
//!
//! 要る拡張のうち 2 つ ([`EXTRA`]) は wgpu が有効にしないので、device を作るときに足す ([`request_device`])。

use std::ffi::CStr;
use std::os::fd::{AsRawFd as _, IntoRawFd as _, OwnedFd};

use ash::{ext, khr, vk};
use wgpu::hal::vulkan::Api as Vulkan;

/// wgpu が自分では有効にしない拡張。
const EXTRA: [&CStr; 2] = [ext::image_drm_format_modifier::NAME, ext::queue_family_foreign::NAME];
/// 使える adapter なら wgpu が有効にする拡張。
const FROM_WGPU: [&CStr; 2] = [ext::external_memory_dma_buf::NAME, khr::external_memory_fd::NAME];
/// 取り込む形式。色の空間の変換はコピーした先で行うので、生の値として読む。
const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

/// 絵の置き場所の 1 枚 (plane)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmabufPlane {
    pub offset: u32,
    pub stride: u32,
}

/// `adapter.request_device` と同じ。Vulkan で上の拡張が全部あれば、それも有効にする。
pub(crate) async fn request_device(
    adapter: &wgpu::Adapter,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
    // SAFETY: hal の adapter は、この guard が生きている間だけ使う。
    let opened = unsafe { adapter.as_hal::<Vulkan>() }.and_then(|a| {
        let caps = a.physical_device_capabilities();
        if !EXTRA.iter().chain(&FROM_WGPU).all(|e| caps.supports_extension(e)) {
            tracing::info!("the GPU driver cannot import dmabufs");
            return None;
        }
        let add = Box::new(|args: wgpu::hal::vulkan::CreateDeviceCallbackArgs<'_, '_, '_>| args.extensions.extend(EXTRA));
        // SAFETY: 足すのは、対応を確かめた拡張だけ。wgpu が決めた分は消さない。
        unsafe { a.open_with_callback(desc.required_features, &desc.required_limits, &desc.memory_hints, Some(add)) }
            .inspect_err(|e| tracing::warn!(%e, "device with dmabuf import failed; retrying without it"))
            .ok()
    });
    match opened {
        // SAFETY: この adapter から、同じ desc で開いた device。
        Some(open) => unsafe { adapter.create_device_from_hal(open, desc) },
        None => adapter.request_device(desc).await,
    }
}

/// `device` が取り込める modifier (1 つも無ければ、取り込めない)。
#[must_use]
pub fn importable_modifiers(device: &wgpu::Device) -> Vec<u64> {
    importable(device).into_iter().map(|(modifier, _)| modifier).collect()
}

/// 取り込める modifier と、その plane の数。
fn importable(device: &wgpu::Device) -> Vec<(u64, u32)> {
    // SAFETY: hal の device は、この guard が生きている間だけ使う。
    let Some(hal) = (unsafe { device.as_hal::<Vulkan>() }) else { return Vec::new() };
    if !EXTRA.iter().chain(&FROM_WGPU).all(|e| hal.enabled_device_extensions().contains(e)) {
        return Vec::new();
    }
    let instance = hal.shared_instance().raw_instance();
    let query = |list: &mut vk::DrmFormatModifierPropertiesListEXT<'_>| {
        let mut out = vk::FormatProperties2::default().push_next(list);
        // SAFETY: physical device はこの instance のもの。
        unsafe { instance.get_physical_device_format_properties2(hal.raw_physical_device(), FORMAT, &mut out) };
    };
    let mut count = vk::DrmFormatModifierPropertiesListEXT::default();
    query(&mut count);
    let mut found = vec![vk::DrmFormatModifierPropertiesEXT::default(); count.drm_format_modifier_count as usize];
    query(&mut vk::DrmFormatModifierPropertiesListEXT::default().drm_format_modifier_properties(&mut found));
    found
        .iter()
        .filter(|m| m.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::TRANSFER_SRC))
        .map(|m| (m.drm_format_modifier, m.drm_format_modifier_plane_count))
        .collect()
}

/// 取り込んだ image。GPU が使い終わってから落とすこと ([`crate::WindowPainter::copy`] の `done` が持って返す)。
pub struct DmabufImage {
    device: wgpu::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    width: u32,
    height: u32,
}

impl DmabufImage {
    /// `fds` は plane ごと (全部が同じ buffer を指す)。`modifier` は [`importable_modifiers`] のどれか。
    ///
    /// # Errors
    /// driver が受けない / 大きさが足りない。
    pub fn import(
        device: &wgpu::Device,
        (width, height): (u32, u32),
        modifier: u64,
        planes: &[DmabufPlane],
        fds: Vec<OwnedFd>,
    ) -> Result<Self, String> {
        let max = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(format!("size {width}x{height}"));
        }
        let expected = importable(device).into_iter().find(|(m, _)| *m == modifier).map(|(_, planes)| planes as usize);
        if expected != Some(planes.len()) || fds.len() != planes.len() {
            return Err(format!("modifier {modifier:#x} with {} planes and {} fds", planes.len(), fds.len()));
        }
        let fd = one_buffer(fds)?;
        // SAFETY: hal の device は、この guard が生きている間だけ使う。
        let hal = unsafe { device.as_hal::<Vulkan>() }.ok_or("not a Vulkan device")?;
        let raw = hal.raw_device();
        let layouts: Vec<_> = planes
            .iter()
            .map(|p| vk::SubresourceLayout::default().offset(p.offset.into()).row_pitch(p.stride.into()))
            .collect();
        let mut tiling = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(modifier)
            .plane_layouts(&layouts);
        let mut external =
            vk::ExternalMemoryImageCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(FORMAT)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::TRANSFER_SRC)
            .push_next(&mut tiling)
            .push_next(&mut external);
        // SAFETY: info が指すものは、この関数の間生きている。
        let image = unsafe { raw.create_image(&info, None) }.map_err(|e| format!("create_image: {e}"))?;
        match import_memory(&hal, image, fd) {
            Ok(memory) => Ok(Self { device: device.clone(), image, memory, width, height }),
            Err(e) => {
                // SAFETY: いま作った、まだ誰も使っていない image。
                unsafe { raw.destroy_image(image, None) };
                Err(e)
            }
        }
    }

    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// `dst` へ写す命令を積む。`dst` は、先の command buffer で `COPY_DST` にしてあること。
    pub(crate) fn record_copy(&self, encoder: &mut wgpu::CommandEncoder, dst: &wgpu::Texture) {
        // SAFETY: どの handle も同じ device のもので、積むのは全体のコピーと、その前後の所有権の受け渡しだけ。
        // wgpu の追跡と食い違うのは `dst` の layout だけで、それは呼び出し側が揃える。
        unsafe {
            let (Some(hal), Some(dst)) = (self.device.as_hal::<Vulkan>(), dst.as_hal::<Vulkan>()) else { return };
            let (raw, family, dst) = (hal.raw_device(), hal.queue_family_index(), dst.raw_handle());
            encoder.as_hal_mut::<Vulkan, _, _>(|enc| {
                let Some(enc) = enc else { return };
                let cb = enc.raw_handle();
                let range = vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1);
                let barrier = vk::ImageMemoryBarrier::default().image(self.image).subresource_range(range);
                let acquire = barrier
                    .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                    .dst_queue_family_index(family)
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
                let release = barrier
                    .src_queue_family_index(family)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_access_mask(vk::AccessFlags::TRANSFER_READ);
                let layers =
                    vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
                let region = vk::ImageCopy::default()
                    .src_subresource(layers)
                    .dst_subresource(layers)
                    .extent(vk::Extent3D { width: self.width, height: self.height, depth: 1 });
                let (top, transfer, bottom) = (
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                );
                let none = vk::DependencyFlags::empty();
                raw.cmd_pipeline_barrier(cb, top, transfer, none, &[], &[], &[acquire]);
                raw.cmd_copy_image(
                    cb,
                    self.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    dst,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
                raw.cmd_pipeline_barrier(cb, transfer, bottom, none, &[], &[], &[release]);
            });
        }
    }
}

/// 全部の plane が同じ buffer にあることを確かめて、その fd を返す (別々の memory に分けた取り込みはしない)。
fn one_buffer(fds: Vec<OwnedFd>) -> Result<OwnedFd, String> {
    use std::os::unix::fs::MetadataExt as _;
    let mut files = fds.into_iter().map(std::fs::File::from);
    let first = files.next().ok_or("no fd")?;
    let ino = |f: &std::fs::File| f.metadata().map(|m| (m.dev(), m.ino())).map_err(|e| e.to_string());
    let want = ino(&first)?;
    for f in files {
        if ino(&f)? != want {
            return Err("planes are in different buffers".into());
        }
    }
    Ok(first.into())
}

fn import_memory(hal: &wgpu::hal::vulkan::Device, image: vk::Image, fd: OwnedFd) -> Result<vk::DeviceMemory, String> {
    let raw = hal.raw_device();
    let ext = khr::external_memory_fd::Device::new(hal.shared_instance().raw_instance(), raw);
    let dma_buf = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
    // SAFETY: image はこの device のもの。fd は driver が受け取った (= 成功した) ときだけ手放し、失敗なら自分で閉じる。
    unsafe {
        let need = raw.get_image_memory_requirements(image);
        let mut props = vk::MemoryFdPropertiesKHR::default();
        ext.get_memory_fd_properties(dma_buf, fd.as_raw_fd(), &mut props).map_err(|e| format!("fd properties: {e}"))?;
        let types = need.memory_type_bits & props.memory_type_bits;
        if types == 0 {
            return Err("no memory type fits".into());
        }
        // 相手の言う配置を信じて外を読まないよう、実物の大きさを確かめる。
        let actual = u64::try_from(libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END)).unwrap_or(0);
        if actual < need.size {
            return Err(format!("dmabuf has {actual} bytes, the image needs {}", need.size));
        }
        let raw_fd = fd.into_raw_fd();
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let mut import = vk::ImportMemoryFdInfoKHR::default().handle_type(dma_buf).fd(raw_fd);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(need.size)
            .memory_type_index(types.trailing_zeros())
            .push_next(&mut dedicated)
            .push_next(&mut import);
        let memory = raw.allocate_memory(&info, None).map_err(|e| {
            libc::close(raw_fd);
            format!("import: {e}")
        })?;
        raw.bind_image_memory(image, memory, 0).map_err(|e| {
            raw.free_memory(memory, None);
            format!("bind: {e}")
        })?;
        Ok(memory)
    }
}

impl Drop for DmabufImage {
    fn drop(&mut self) {
        // SAFETY: 自分で作ったもので、GPU は使い終わっている (型の doc)。
        unsafe {
            if let Some(hal) = self.device.as_hal::<Vulkan>() {
                hal.raw_device().destroy_image(self.image, None);
                hal.raw_device().free_memory(self.memory, None);
            }
        }
    }
}
