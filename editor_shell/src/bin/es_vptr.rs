//! `make test-wayland` 用の仮想ポインタ (zwlr_virtual_pointer_v1)。wlrctl は呼ぶたびに pointer を作って壊すので、
//! seat の pointer の capability が出入りして、押したまま動かす・続けてクリックする、ができない。1 本の pointer を
//! 持ったまま、引数の手順を順に流す。
//!
//! ```text
//! es_vptr [abs X Y] [down BTN] [up BTN] [click BTN] [wheel DY] [sleep MS] ...
//! ```
//! 座標は output (1 枚目) の左上からの px。BTN は linux の button code (左 = 272)。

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
    delegate_noop!(St: ZwlrVirtualPointerManagerV1);
    delegate_noop!(St: ZwlrVirtualPointerV1);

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
