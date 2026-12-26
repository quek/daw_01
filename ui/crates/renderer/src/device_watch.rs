//! device のエラーの見張り。窓 ([`crate::Renderer`]) と書き出し ([`crate::OffscreenRenderer`]) の device が同じものを使う。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// device を失ったら立つ旗を返す。
///
/// - device lost: エラーの経路では観測できず (`device.rs` の module doc)、callback が唯一の検出口。
/// - **GPU のメモリ不足**: wgpu の既定はアプリごと落とす。確保に失敗した texture は使えないので、device を失ったのと同じに
///   扱い、作り直しと書き出しの中止に任せる。その後に続く検証エラー (使えない texture の参照) は二次症状。
/// - それ以外の検証エラーはこちらの誤りなので、wgpu の既定と同じく落とす。
pub(crate) fn watch(device: &wgpu::Device, purpose: &'static str) -> Arc<AtomicBool> {
    let lost = Arc::new(AtomicBool::new(false));
    // どちらも任意のスレッドから呼ばれる。ここでは記録だけ (復旧は GUI スレッドが次のフレームで見て駆動する)。
    device.set_device_lost_callback({
        let lost = Arc::clone(&lost);
        move |reason, msg| {
            // `Destroyed` は `Device::destroy` を呼んだ側の意図的な片付け。復旧を起動すると自前の破棄でループしうる。
            if matches!(reason, wgpu::DeviceLostReason::Destroyed) {
                tracing::debug!(purpose, message = %msg, "wgpu device destroyed");
                return;
            }
            lost.store(true, Ordering::Release);
            tracing::warn!(purpose, ?reason, message = %msg, "wgpu device lost");
        }
    });
    device.on_uncaptured_error(Arc::new({
        let lost = Arc::clone(&lost);
        move |error| {
            if matches!(error, wgpu::Error::OutOfMemory { .. }) {
                if !lost.swap(true, Ordering::AcqRel) {
                    tracing::error!(purpose, "GPU のメモリが足りない");
                }
            } else if lost.load(Ordering::Acquire) {
                tracing::debug!(purpose, %error, "失われた device のエラー");
            } else {
                panic!("wgpu error ({purpose}): {error}");
            }
        }
    }));
    lost
}

#[cfg(test)]
mod tests {
    use super::*;

    /// メモリ不足でアプリごと落とさない。予算の上限を 0% にして、どの確保も失敗させる。
    #[test]
    fn running_out_of_memory_loses_the_device_instead_of_panicking() {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        desc.memory_budget_thresholds.for_resource_creation = Some(0);
        let instance = wgpu::Instance::new(desc);
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            return; // GPU も lavapipe も無い
        };
        let Ok((device, _queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
            return; // 初期化用の buffer も確保できない driver
        };
        let lost = watch(&device, "test");
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        assert!(lost.load(Ordering::Acquire));
        // 使えない texture を触っても落ちない。
        let _ = texture.create_view(&wgpu::TextureViewDescriptor::default());
    }
}
