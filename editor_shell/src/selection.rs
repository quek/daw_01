//! clipboard の橋渡し (docs/plan_wayland_native.md §8 の P8)。入れ子の X の CLIPBOARD と親の `wl_data_device` の selection を
//! 相互に写す (PRIMARY は写さない)。
//!
//! - **X → 親** (プラグインで copy): XWM が X の所有者の変更を `new_selection` で知らせる → 親に `wl_data_source` を作って
//!   `set_selection`。親の compositor は **keyboard focus を持つ client の serial** でないと受け付けない (持たない client の
//!   `set_selection` は黙って捨てる) ので、エディタが focus を持たないときは保留し、次の `wl_keyboard.enter` で出す。
//!   親の相手が読みに来たら (`send_request`) XWM の `send_selection` へ fd を渡す。
//! - **親 → X** (外で copy → プラグインで paste): 親の `selection` event の offer を X の所有として XWM に知らせ、X の client が読みに来たら
//!   (`XwmHandler::send_selection`) 親の offer の `receive` へ fd をそのまま渡す。
//! - **本体の中のエディタ**は親の focus を持たないので、上の 2 つの代わりに、daw_gui と文字列だけを受け渡す (`mirror.rs`)。
//! - 自分が出した selection が親から戻ってくる (自分の source の echo) のは無視する。

use std::os::fd::OwnedFd;

use smithay::wayland::selection::SelectionTarget;
use smithay_client_toolkit::data_device_manager::data_device::DataDeviceData;
use smithay_client_toolkit::data_device_manager::data_offer::{SelectionOffer, receive_to_fd};
use smithay_client_toolkit::data_device_manager::data_source::CopyPasteSource;
use smithay_client_toolkit::reexports::client::Proxy;
use smithay_client_toolkit::reexports::client::protocol::wl_data_device::WlDataDevice;
use smithay_client_toolkit::reexports::client::protocol::wl_data_source::WlDataSource;
use tracing::{debug, warn};

use crate::shell::Shell;

/// X が内部で使う target (mime ではない)。親へ広告しない。
fn is_x_internal(mime: &str) -> bool {
    matches!(
        mime,
        "TARGETS"
            | "TIMESTAMP"
            | "MULTIPLE"
            | "SAVE_TARGETS"
            | "DELETE"
            | "INSERT_PROPERTY"
            | "INSERT_SELECTION"
    )
}

/// daw_gui から受けた文字列を、読みに来た X の client へ渡す。相手が読むまで塞がりうるので、別のスレッドで書く。
pub(crate) fn write_text(text: std::sync::Arc<str>, fd: OwnedFd) {
    let spawned = std::thread::Builder::new().name("hand over text".into()).spawn(move || {
        use std::io::Write as _;
        use std::os::fd::AsRawFd as _;
        // XWM の pipe は非ブロックで来る。そのままだと、pipe に入りきらない分が途中で切れる。
        // SAFETY: 自分が持っている fd の flag を変えるだけ (読む側の fd の flag は別)。
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, 0) } != 0 {
            warn!(error = %std::io::Error::last_os_error(), "pipe をブロックにできない");
        }
        if let Err(error) = std::fs::File::from(fd).write_all(text.as_bytes()) {
            debug!(%error, "相手が文字列を最後まで読まなかった");
        }
    });
    if let Err(e) = spawned {
        warn!(%e, "文字列を渡す thread を作れない");
    }
}

/// 状態 (`Shell::sel`)。
#[derive(Default)]
pub(crate) struct Selection {
    /// 親へ出している、X 所有の selection。
    source: Option<CopyPasteSource>,
    /// keyboard focus が無くて出せなかった X の selection の mime。
    pending: Option<Vec<String>>,
    /// 親の selection (X の client が読む相手)。
    parent: Option<SelectionOffer>,
    /// 本体の中のエディタへ渡す、daw_gui のクリップボードの文字列。`parent` より優先する。
    from_gui: Option<std::sync::Arc<str>>,
}

impl Selection {
    pub(crate) fn set_from_gui(&mut self, text: String) {
        (self.source, self.pending) = (None, None);
        self.from_gui = Some(text.into());
    }
}

impl Shell {
    /// X の CLIPBOARD の所有者が変わった (`mimes` が `None` なら空になった)。
    pub(crate) fn x_clipboard_changed(&mut self, mimes: Option<Vec<String>>) {
        debug!(?mimes, kb_serial = ?self.p.kb_serial, "X clipboard changed");
        let mimes: Option<Vec<String>> = mimes
            .map(|m| m.into_iter().filter(|m| !is_x_internal(m)).collect())
            .filter(|m: &Vec<String>| !m.is_empty());
        self.sel.from_gui = None;
        if self.key_source == crate::input::InputSource::Panel
            && let Some(mimes) = &mimes
        {
            // 親へ出すには自分の窓の focus が要る。本体の中では、focus を持つ daw_gui に出してもらう。
            (self.sel.source, self.sel.pending) = (None, None);
            self.send_copy_to_gui(mimes);
            return;
        }
        self.sel.pending = mimes;
        if self.sel.pending.is_none() {
            self.sel.source = None;
            return;
        }
        self.flush_pending_selection();
    }

    /// 保留中の X の selection を、親の keyboard serial があれば出す。`wl_keyboard.enter` からも呼ぶ。
    pub(crate) fn flush_pending_selection(&mut self) {
        let (Some(serial), Some(manager), Some(device)) = (
            self.p.kb_serial,
            self.p.data_devices.as_ref(),
            self.p.data_device.as_ref(),
        ) else {
            return;
        };
        let Some(mimes) = self.sel.pending.take() else {
            return;
        };
        let source = manager.create_copy_paste_source(&self.p.qh, mimes.iter().map(String::as_str));
        source.set_selection(device, serial);
        debug!(?mimes, "X clipboard offered to the parent");
        self.sel.source = Some(source);
    }

    /// `source` は X の clipboard を親へ出している source か。
    pub(crate) fn is_selection_source(&self, source: &WlDataSource) -> bool {
        self.sel
            .source
            .as_ref()
            .is_some_and(|s| s.inner() == source)
    }

    /// 親の相手が X の selection を読みに来た。
    pub(crate) fn selection_send_request(&mut self, mime: String, fd: OwnedFd) {
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(e) = xwm.send_selection(SelectionTarget::Clipboard, mime, fd)
        {
            warn!(%e, "X の clipboard を親へ送れない");
        }
    }

    /// 親が自分の source を捨てた (他の client が selection を取った)。
    pub(crate) fn selection_cancelled(&mut self, source: &WlDataSource) -> bool {
        if self
            .sel
            .source
            .as_ref()
            .is_some_and(|s| s.inner() == source)
        {
            self.sel.source = None;
            return true;
        }
        false
    }

    /// 親の `wl_data_device.selection`。
    pub(crate) fn parent_selection_changed(&mut self, dd: &WlDataDevice) {
        if self.sel.source.is_some() || self.sel.pending.is_some() {
            return; // 自分が出した selection の echo、または出す前 (X の所有が優先)。
        }
        let offer = dd
            .data::<DataDeviceData>()
            .and_then(DataDeviceData::selection_offer);
        let mimes = offer
            .as_ref()
            .map(|o| o.with_mime_types(<[String]>::to_vec));
        self.sel.parent = offer;
        self.sel.from_gui = None;
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(e) = xwm.new_selection(SelectionTarget::Clipboard, mimes)
        {
            warn!(%e, "親の clipboard を X へ知らせられない");
        }
    }

    /// X の client が (親の) selection を読みに来た。
    pub(crate) fn x_reads_parent_selection(&mut self, mime: String, fd: OwnedFd) {
        if let Some(text) = self.sel.from_gui.clone() {
            write_text(text, fd);
            return;
        }
        match &self.sel.parent {
            Some(offer) => receive_to_fd(offer.inner(), mime, fd),
            None => debug!("親の selection が無い"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::os::fd::{FromRawFd as _, OwnedFd};

    /// pipe (64 KiB) に入りきらない文字列も、遅れて読む相手に全部届く。XWM と同じ非ブロックの pipe で。
    #[test]
    fn text_longer_than_the_pipe_arrives_whole() {
        let mut fds = [0; 2];
        // SAFETY: 2 要素の配列に書かせ、できた fd を 1 回ずつ所有する。
        let (read, write) = unsafe {
            assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK), 0);
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        };
        let text = "file:///a%20b.wav\r\n".repeat(10_000);
        super::write_text(text.as_str().into(), write);
        let (mut read, mut got) = (std::fs::File::from(read), Vec::new());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(20));
            match read.read_to_end(&mut got) {
                Ok(_) => break,
                Err(e) => assert!(e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < end, "{e}"),
            }
        }
        assert_eq!(got.len(), text.len());
    }
}
