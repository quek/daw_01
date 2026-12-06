//! WSL2 の GPU の回避策 (daw_plugin_host の側)。理由と一次データの正本は daw-ui の renderer の
//! `ui/crates/renderer/src/wsl_quirks.rs` (「dzn を unload させない」)。
//!
//! プラグインの GUI が OpenGL / Vulkan で描くと、Mesa (WSL では D3D12 の上の d3d12 / dzn) が WSL の `libd3d12.so`
//! (→ `libd3d12core.so`) を `dlopen` し、GUI を閉じて context を畳むと `dlclose` する。`libd3d12core.so` は使った
//! スレッドに pthread key の destructor を残すので、unload された後にそのスレッド (plugin-main) が終わると、
//! glibc がもう map されていない destructor を呼んで落ちる。実測 (2026-12-06): x42 fil4 の LV2 の UI (OpenGL) を
//! `--editor-selftest` で開いて閉じると、プロセスの終わりに `__nptl_deallocate_tsd` の中で SIGSEGV
//! (`LD_DEBUG=files` で `libd3d12core.so` の fini が直前に出る)。CLAP / VST3 の GL の GUI も同じ道を通る。
//!
//! GUI を開く前に 1 度読んで handle を手放さなければ参照が残り、unload されない。WSL 以外の Linux にはこのライブラリ
//! が無いので、読めずに何もしない。

/// GUI を開きうるスレッドを始めるときに呼ぶ (何度呼んでもよい — 2 度目以降も読むだけで、参照が増えるだけ)。
pub fn pin_wsl_d3d12() {
    for name in ["libd3d12.so", "libd3d12core.so"] {
        // SAFETY: WSL の D3D12 の共有ライブラリを読むだけ (Mesa も同じものを読む)。読めた handle は意図して閉じない
        // (module doc)。
        if let Ok(lib) = unsafe { libloading::Library::new(name) } {
            std::mem::forget(lib);
            tracing::info!(name, "pinned WSL D3D12 library (never unloaded — plugin GUI teardown crash workaround)");
        }
    }
}
