//! Linux の「エディタ窓で拾ったキーをホスト (daw_gui) へ返す」の口。判定の考え方は Windows 版
//! (`editor_keys.rs`) の module doc。
//!
//! **未実装** (docs/linux.md「まだ無いもの」): Windows はプラグインが使わなかったキーを親窓への転送で見分けるが、
//! X11 にはその作法が無い。状態だけ持ち、daw_gui からの設定 (転送するキー / 全キー送り) を受け付ける。

use std::cell::RefCell;
use std::collections::HashSet;

use common::protocol::{DeviceAddr, KeyChord, PluginEvent};
use tokio::sync::mpsc::UnboundedSender;

/// エディタ窓のキー横取りに要る状態 (Windows 版と同じ役割。plugin-main スレッドの thread-local)。
#[derive(Default)]
pub struct KeyRouter {
    forwarded_keys: Vec<KeyChord>,
    send_all_keys: HashSet<DeviceAddr>,
    editors: Vec<(DeviceAddr, u64)>,
    evt_tx: Option<UnboundedSender<PluginEvent>>,
}

thread_local! {
    static ROUTER: RefCell<KeyRouter> = RefCell::new(KeyRouter::default());
}

/// plugin-main スレッドの [`KeyRouter`] を借りて更新する。
pub fn with_router<R>(f: impl FnOnce(&mut KeyRouter) -> R) -> R {
    ROUTER.with(|r| f(&mut r.borrow_mut()))
}

impl KeyRouter {
    pub fn set_forwarded_keys(&mut self, chords: Vec<KeyChord>) {
        self.forwarded_keys = chords;
    }

    pub fn set_send_all_keys(&mut self, device: DeviceAddr, enabled: bool) {
        if enabled {
            self.send_all_keys.insert(device);
        } else {
            self.send_all_keys.remove(&device);
        }
    }

    pub fn register_editor(&mut self, device: DeviceAddr, window: u64) {
        self.unregister_editor(device);
        self.editors.push((device, window));
    }

    pub fn unregister_editor(&mut self, device: DeviceAddr) {
        self.editors.retain(|(id, _)| *id != device);
    }
}

/// plugin-main で張った横取りの寿命 (Windows 版はフック。ここでは送り口を持たせるだけ)。
pub struct KeyHook;

pub fn install_hook(evt_tx: UnboundedSender<PluginEvent>) -> KeyHook {
    with_router(|r| r.evt_tx = Some(evt_tx));
    KeyHook
}

/// Windows 版はフックを連鎖の先頭へ張り直す。ここでは何もしない。
pub fn reinstall_hook() {}
