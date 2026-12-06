/// 本体窓の OS の handle (Windows: `HWND` / Linux: X11 の Window id)。`winit::Window` を持たない場所
/// (`AppData` / background thread / 他のプロセス) へ本体窓を指して渡すための値。用途は
/// native file dialog (rfd) を background thread で **owner-modal** に開く parent、プラグインのエディタ窓の
/// owner (plugin_host が窓を作る — `PluginCommand::OpenSlotGuiEmbedded`)、OS のファイルドラッグの起点。
///
/// `rfd::FileDialog::set_parent` は `HasWindowHandle + HasDisplayHandle` を要求するので、この値から raw handle を
/// その場で組み直す。rfd は set_parent で raw handle を吸い出して `Send` な `FileDialog` に格納するだけなので、
/// dialog 構築時 (GUI スレッド) にしか参照されない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsWindow(u64);

impl OsWindow {
    /// 0 (= 窓が無い) は `None`。
    pub fn from_raw(raw: u64) -> Option<Self> {
        (raw != 0).then_some(Self(raw))
    }

    pub fn raw(self) -> u64 {
        self.0
    }

    /// Windows の `HWND` (isize)。
    #[cfg(windows)]
    pub fn hwnd(self) -> isize {
        self.0 as isize
    }
}

impl raw_window_handle::HasWindowHandle for OsWindow {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        #[cfg(windows)]
        let raw = {
            let hwnd = std::num::NonZeroIsize::new(self.hwnd()).ok_or(raw_window_handle::HandleError::Unavailable)?;
            raw_window_handle::RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(hwnd))
        };
        #[cfg(not(windows))]
        let raw = raw_window_handle::RawWindowHandle::Xlib(raw_window_handle::XlibWindowHandle::new(
            std::ffi::c_ulong::try_from(self.0).map_err(|_| raw_window_handle::HandleError::Unavailable)?,
        ));
        // SAFETY: 本体窓の handle。dialog は本体窓の子操作 (owner-modal) で本体窓より先に閉じるため、handle が
        // 使われる間は窓が生きている。
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

impl raw_window_handle::HasDisplayHandle for OsWindow {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        // dialog の backend は parent の窓 id しか見ないが (Windows: HWND / xdg-portal: "x11:<id>")、
        // set_parent の trait bound を満たすため中身の無い display handle を返す。
        #[cfg(windows)]
        let raw = raw_window_handle::RawDisplayHandle::Windows(raw_window_handle::WindowsDisplayHandle::new());
        #[cfg(not(windows))]
        let raw = raw_window_handle::RawDisplayHandle::Xlib(raw_window_handle::XlibDisplayHandle::new(None, 0));
        Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(raw) })
    }
}
