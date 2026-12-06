//! Linux の「エディタ窓で拾ったキーをホスト (daw_gui) へ返す」の口 (r.md #36)。何を返すか (daw_gui の
//! `SHORTCUTS` の `forward_from_external_window` = Space / Shift+Space / Ctrl+S / Ctrl+Shift+W) と、デバイスごとの
//! 逃げ道 (「全キーをプラグインへ」= [`PluginCommand::SetEditorSendAllKeys`]) は Windows 版 (`editor_keys.rs`) と同じ。
//!
//! # Windows と違うところ: プラグインより先にホストが取る
//!
//! Windows 版は「プラグインが使わなかったキー」だけを返す (JUCE / iPlug2 が未消化のキーを親窓へ返す作法と、
//! テキスト欄の caret で見分ける)。X11 にはどちらも無い:
//! - JUCE の Linux 版は消化したかの結果を捨て、親へ返さない (`juce_XWindowSystem_linux.cpp` の
//!   `handleKeyPressEvent`。Windows 版は `forwardMessageToParent`)。VSTGUI も X のキーを直接読んで返さない。
//! - XEmbed にも CLAP にも「このキーは要らない」を返す経路が無い。VST3 の `IPlugView::onKeyDown` は戻り値で返せる
//!   設計だが、Linux では SDK の editorhost も JUCE のホストも Ardour も呼ばず、プラグインも X から直接読む。
//!
//! そこで、Linux の主な DAW と同じく **転送するキーはホストが先に取る** (Bitwig 3.2 "When plug-in window is focused,
//! allow key events to still work as though the Bitwig window was focused"、REAPER と Ardour は既定でホストが取り、
//! プラグインごとに切り替える)。エディタ窓に passive key grab を掛ける (`editor_window::set_key_grabs`)。
//! プラグインのテキスト欄に Space を打つときは、そのデバイスで「全キーをプラグインへ」を ON にする (grab を外す)。
//! 2026-12-06 にユーザーが選んだ。
//!
//! grab の性質上、掴んだキーを押している間は他のキーも (押下も解放も) ホストへ来てプラグインに届かない (例: 鍵盤
//! 入力を持つ synth で音を押さえたまま Space を押し、その間に離すと、プラグインは離したことを知らない)。
//!
//! [`PluginCommand::SetEditorSendAllKeys`]: common::protocol::PluginCommand::SetEditorSendAllKeys

use std::cell::RefCell;
use std::collections::HashSet;

use common::protocol::{DeviceAddr, KeyChord, PluginEvent};
use tokio::sync::mpsc::UnboundedSender;

use crate::editor_window::{self, KeyGrab};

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
        for &(device, window) in &self.editors {
            self.grab(device, window);
        }
    }

    pub fn set_send_all_keys(&mut self, device: DeviceAddr, enabled: bool) {
        if enabled {
            self.send_all_keys.insert(device);
        } else {
            self.send_all_keys.remove(&device);
        }
        if let Some(&(_, window)) = self.editors.iter().find(|(d, _)| *d == device) {
            self.grab(device, window);
        }
    }

    pub fn register_editor(&mut self, device: DeviceAddr, window: u64) {
        self.unregister_editor(device);
        self.editors.push((device, window));
        self.grab(device, window);
    }

    pub fn unregister_editor(&mut self, device: DeviceAddr) {
        for (_, window) in self.editors.extract_if(.., |(d, _)| *d == device) {
            // 窓を残したまま外す経路 (固まったプラグインの窓を隠すだけ) のため。壊した窓には何もしない。
            editor_window::set_key_grabs(window, &[]);
        }
    }

    /// `window` に掛ける grab を、今の転送キーと「全キーをプラグインへ」に合わせ直す。
    fn grab(&self, device: DeviceAddr, window: u64) {
        let keys: Vec<KeyGrab> = if self.send_all_keys.contains(&device) {
            Vec::new()
        } else {
            self.forwarded_keys
                .iter()
                .filter_map(|c| {
                    let key = key_grab(c);
                    if key.is_none() {
                        tracing::warn!(vk = c.vk, "forwarded editor key has no X11 keysym; not taken from plugin editors");
                    }
                    key
                })
                .collect()
        };
        editor_window::set_key_grabs(window, &keys);
    }
}

/// plugin-main で張った横取りの寿命 (Windows 版はフック。ここでは送り口を持たせるだけ)。
pub struct KeyHook;

pub fn install_hook(evt_tx: UnboundedSender<PluginEvent>) -> KeyHook {
    with_router(|r| r.evt_tx = Some(evt_tx));
    KeyHook
}

/// Windows 版はフックを連鎖の先頭へ張り直す。X11 の grab は窓に付くので張り直しは要らない。
pub fn reinstall_hook() {}

/// エディタ窓で掴んだキーが押された (`editor_window` から。自動リピートは既に除いてある)。転送したら true
/// (grab の間に押された転送しないキーは false)。
pub fn on_grabbed_key(window: u64, key: KeyGrab) -> bool {
    with_router(|r| {
        let Some(device) = r.editors.iter().find(|(_, w)| *w == window).map(|(d, _)| *d) else { return false };
        let Some(chord) = r.forwarded_keys.iter().find(|c| key_grab(c) == Some(key)).copied() else { return false };
        tracing::info!(?device, vk = chord.vk, "editor key: taken from the plugin editor and forwarded to daw_gui");
        if let Some(tx) = r.evt_tx.as_ref() {
            let _ = tx.send(PluginEvent::EditorKey { device, chord });
        }
        true
    })
}

/// キー配列が変わった (grab は keycode に掛かっているので掴み直す)。
pub fn regrab_all() {
    with_router(|r| {
        for &(device, window) in &r.editors {
            r.grab(device, window);
        }
    });
}

fn key_grab(chord: &KeyChord) -> Option<KeyGrab> {
    Some(KeyGrab { keysym: keysym_of_vk(chord.vk)?, shift: chord.shift, ctrl: chord.ctrl, alt: chord.alt })
}

/// Win32 の仮想キー (daw_gui の `shortcuts::win32_vk` が出しうるもの) → 修飾なしの X keysym
/// (`X11/keysymdef.h`。英字は小文字の keysym — キー配列の 1 列目)。
fn keysym_of_vk(vk: u16) -> Option<u32> {
    Some(match vk {
        0x20 => 0x0020,                                // space
        0x30..=0x39 => u32::from(vk),                  // XK_0..XK_9
        0x41..=0x5A => u32::from(vk) + 0x20,           // XK_a..XK_z
        0x70..=0x87 => 0xffbe + u32::from(vk - 0x70),  // XK_F1..XK_F24
        0x0D => 0xff0d,                                // Return
        0x1B => 0xff1b,                                // Escape
        0x09 => 0xff09,                                // Tab
        0x08 => 0xff08,                                // BackSpace
        0x2E => 0xffff,                                // Delete
        0x2D => 0xff63,                                // Insert
        0x24 => 0xff50,                                // Home
        0x23 => 0xff57,                                // End
        0x21 => 0xff55,                                // Prior (PageUp)
        0x22 => 0xff56,                                // Next (PageDown)
        0x25 => 0xff51,                                // Left
        0x26 => 0xff52,                                // Up
        0x27 => 0xff53,                                // Right
        0x28 => 0xff54,                                // Down
        _ => return None,
    })
}
