//! WSL2 の GPU (Mesa の dzn = D3D12 の上の Vulkan) の回避策。
//!
//! dzn は Vulkan の instance を作るときに WSL の `libd3d12.so` (→ `libd3d12core.so`) を `dlopen` し、instance を
//! 畳むときに `dlclose` する。ところが `libd3d12core.so` は使ったスレッドに pthread key の destructor を残すので、
//! unload された後にそのスレッドが終わると、glibc がもう map されていない destructor を呼んで落ちる
//! (`__nptl_deallocate_tsd` の中の SIGSEGV。daw_gui の mp4 書き出しのように **使い捨てのスレッドで wgpu を作って
//! 捨てる** と再現する — 2026-12 に `render_video` のテストで実測)。
//!
//! instance を作る前にこのプロセスで 1 度読んで handle を手放さなければ、参照が残って unload されない。
//! WSL 以外の Linux にはこのライブラリが無いので、読めずに何もしない。

/// wgpu の instance を作る前に呼ぶ (何度呼んでもよい)。
pub(crate) fn pin_wsl_d3d12() {
    #[cfg(target_os = "linux")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            for name in ["libd3d12.so", "libd3d12core.so"] {
                // SAFETY: WSL の D3D12 の共有ライブラリを読むだけ (dzn も同じものを読む)。読めた handle は
                // 意図して閉じない (module doc)。
                if let Ok(lib) = unsafe { libloading::Library::new(name) } {
                    std::mem::forget(lib);
                }
            }
        });
    }
}
