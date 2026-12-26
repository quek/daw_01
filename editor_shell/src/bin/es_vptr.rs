//! `make test-wayland` 用の仮想ポインタ (zwlr_virtual_pointer_v1)。wlrctl は呼ぶたびに pointer を作って壊すので、
//! seat の pointer の capability が出入りして、押したまま動かす・続けてクリックする、ができない。1 本の pointer を
//! 持ったまま、引数の手順を順に流す。
//!
//! ```text
//! es_vptr [abs X Y] [rel DX DY] [down BTN] [up BTN] [click BTN] [wheel DY] [sleep MS]
//!         [keydown KEY] [keyup KEY] [key KEY] ...
//! ```
//! 座標は output (1 枚目) の左上からの px。BTN は linux の button code (左 = 272)、KEY は evdev の code。
//! キーは us 配列のキーボードとして打つ (`wtype` は打つ文字だけの配列を毎回作るので、`Ctrl` や keycode で掴むキーを
//! 試せない)。

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use std::time::{Duration, Instant};

    use smithay_client_toolkit::reexports::client::globals::{
        GlobalListContents, registry_queue_init,
    };
    use smithay_client_toolkit::reexports::client::protocol::{
        wl_output, wl_pointer, wl_registry, wl_seat,
    };
    use smithay_client_toolkit::reexports::client::{
        Connection, Dispatch, QueueHandle, delegate_noop,
    };
    use smithay::input::keyboard::xkb;
    use smithay_client_toolkit::reexports::client::protocol::wl_keyboard;
    use smithay_client_toolkit::reexports::protocols_misc::zwp_virtual_keyboard_v1::client::{
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    };
    use smithay_client_toolkit::reexports::protocols_wlr::virtual_pointer::v1::client::{
        zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
        zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    };

    #[derive(Default)]
    struct St {
        size: Option<(i32, i32)>,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for St {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_output::WlOutput, ()> for St {
        fn event(
            s: &mut Self,
            _: &wl_output::WlOutput,
            e: wl_output::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_output::Event::Mode { width, height, .. } = e {
                s.size = Some((width, height));
            }
        }
    }
    delegate_noop!(St: ignore wl_seat::WlSeat);
    delegate_noop!(St: ZwpVirtualKeyboardManagerV1);
    delegate_noop!(St: ZwpVirtualKeyboardV1);
    delegate_noop!(St: ZwlrVirtualPointerManagerV1);
    delegate_noop!(St: ZwlrVirtualPointerV1);

    /// us 配列のキーボード。押されている修飾キーも自分で数えて知らせる (仮想キーボードの約束)。
    struct Keyboard {
        proxy: ZwpVirtualKeyboardV1,
        state: xkb::State,
    }

    impl Keyboard {
        fn new(proxy: ZwpVirtualKeyboardV1) -> Result<Self, Box<dyn std::error::Error>> {
            use std::io::{Seek as _, Write as _};
            use std::os::fd::AsFd as _;
            let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
            let map = xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", "us", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)
                .ok_or("us の keymap を作れない")?;
            let text = map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
            let path = std::env::temp_dir().join(format!("es_vptr_{}.xkb", std::process::id()));
            let mut file = std::fs::File::options().read(true).write(true).create_new(true).open(&path)?;
            std::fs::remove_file(&path)?;
            file.write_all(text.as_bytes())?;
            file.write_all(&[0])?;
            file.rewind()?;
            proxy.keymap(wl_keyboard::KeymapFormat::XkbV1 as u32, file.as_fd(), text.len() as u32 + 1);
            Ok(Self { proxy, state: xkb::State::new(&map) })
        }

        fn key(&mut self, time: u32, code: u32, down: bool) {
            self.proxy.key(time, code, u32::from(down));
            let direction = if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up };
            self.state.update_key((code + 8).into(), direction);
            let mods = |kind| self.state.serialize_mods(kind);
            let (held, latched, locked) = (mods(xkb::STATE_MODS_DEPRESSED), mods(xkb::STATE_MODS_LATCHED), mods(xkb::STATE_MODS_LOCKED));
            self.proxy.modifiers(held, latched, locked, 0);
        }
    }

    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<St>(&conn)?;
        let qh = queue.handle();
        let mut st = St::default();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ())?;
        let output: wl_output::WlOutput = globals.bind(&qh, 1..=2, ())?;
        let mgr: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 2..=2, ())?;
        queue.roundtrip(&mut st)?;
        let (w, h) = st.size.ok_or("output の大きさが分からない")?;
        let ptr = mgr.create_virtual_pointer_with_output(Some(&seat), Some(&output), &qh, ());
        queue.roundtrip(&mut st)?;
        let keys: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ())?;
        let mut keyboard = std::env::args()
            .any(|a| a.starts_with("key"))
            .then(|| Keyboard::new(keys.create_virtual_keyboard(&seat, &qh, ())))
            .transpose()?;
        // compositor が新しい pointer を seat に足し、client が wl_pointer を取り直すまで待つ。
        std::thread::sleep(Duration::from_millis(300));
        let t0 = Instant::now();
        let ms = || t0.elapsed().as_millis() as u32;
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut it = args.iter();
        let num = |it: &mut std::slice::Iter<String>| -> Result<i64, Box<dyn std::error::Error>> {
            Ok(it.next().ok_or("引数が足りない")?.parse()?)
        };
        while let Some(op) = it.next() {
            match op.as_str() {
                "abs" => {
                    let (x, y) = (num(&mut it)?, num(&mut it)?);
                    ptr.motion_absolute(ms(), x as u32, y as u32, w as u32, h as u32);
                    ptr.frame();
                }
                "rel" => {
                    let (dx, dy) = (num(&mut it)?, num(&mut it)?);
                    ptr.motion(ms(), dx as f64, dy as f64);
                    ptr.frame();
                }
                "down" | "up" | "click" => {
                    let b = num(&mut it)? as u32;
                    if op != "up" {
                        ptr.button(ms(), b, wl_pointer::ButtonState::Pressed);
                        ptr.frame();
                    }
                    if op != "down" {
                        ptr.button(ms(), b, wl_pointer::ButtonState::Released);
                        ptr.frame();
                    }
                }
                "keydown" | "keyup" | "key" => {
                    let code = num(&mut it)? as u32;
                    let keyboard = keyboard.as_mut().ok_or("キーボードが無い")?;
                    if op != "keyup" {
                        keyboard.key(ms(), code, true);
                    }
                    if op != "keydown" {
                        keyboard.key(ms(), code, false);
                    }
                }
                "wheel" => {
                    let dy = num(&mut it)? as f64;
                    ptr.axis_source(wl_pointer::AxisSource::Wheel);
                    ptr.axis(ms(), wl_pointer::Axis::VerticalScroll, dy * 15.0);
                    ptr.axis_discrete(ms(), wl_pointer::Axis::VerticalScroll, dy * 15.0, dy as i32);
                    ptr.frame();
                }
                "sleep" => {
                    conn.flush()?;
                    std::thread::sleep(Duration::from_millis(num(&mut it)? as u64));
                }
                other => return Err(format!("unknown op {other}").into()),
            }
            queue.roundtrip(&mut st)?;
        }
        ptr.destroy();
        queue.roundtrip(&mut st)?;
        Ok(())
    }
}
