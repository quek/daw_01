//! WSL2 の GPU (Mesa の dzn = D3D12 の上の Vulkan) の回避策。
//!
//! # dzn を選ばせる
//!
//! dzn は Vulkan の適合認定を受けていない (`conformanceVersion` 0。起動時の "dzn is not a conformant Vulkan
//! implementation")。wgpu は認定の無いドライバーを、`InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER` が無い限り
//! 候補から隠す (`wgpu-hal` `vulkan/adapter.rs` の "Adapter is not Vulkan compliant, hiding adapter") ので、WSL では
//! 残った llvmpipe (CPU で描く lavapipe) が選ばれ、GUI の描画が CPU を使い切っていた (2026-12: 再生中に 28 本の
//! `llvmpipe` スレッドが 6 コア分を使い、RT 優先度の無い daw_audio が underrun した)。WSL の D3D12 があるときだけ
//! この flag を立てる ([`pin_wsl_d3d12`] の戻り値) — 他の Linux で認定の無いドライバーを選ぶようには変えない。
//!
//! # dzn を unload させない
//!
//! dzn は Vulkan の instance を作るときに WSL の `libd3d12.so` (→ `libd3d12core.so`) を `dlopen` し、instance を
//! 畳むときに `dlclose` する。ところが `libd3d12core.so` は使ったスレッドに pthread key の destructor を残すので、
//! unload された後にそのスレッドが終わると、glibc がもう map されていない destructor を呼んで落ちる
//! (`__nptl_deallocate_tsd` の中の SIGSEGV。daw_gui の mp4 書き出しのように **使い捨てのスレッドで wgpu を作って
//! 捨てる** と再現する — 2026-12 に `render_video` のテストで実測)。
//!
//! instance を作る前にこのプロセスで 1 度読んで handle を手放さなければ、参照が残って unload されない。
//! WSL 以外の Linux にはこのライブラリが無いので、読めずに何もしない。

/// wgpu の instance を作る前に呼ぶ (何度呼んでもよい)。WSL の D3D12 がある (= dzn を使う) なら true。
pub(crate) fn pin_wsl_d3d12() -> bool {
    #[cfg(target_os = "linux")]
    {
        static ON_WSL_GPU: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON_WSL_GPU.get_or_init(|| {
            let mut loaded = false;
            for name in ["libd3d12.so", "libd3d12core.so"] {
                // SAFETY: WSL の D3D12 の共有ライブラリを読むだけ (dzn も同じものを読む)。読めた handle は
                // 意図して閉じない (module doc)。
                if let Ok(lib) = unsafe { libloading::Library::new(name) } {
                    std::mem::forget(lib);
                    loaded = true;
                }
            }
            loaded
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}
