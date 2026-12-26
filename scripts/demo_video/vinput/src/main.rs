//! デモ撮影用の仮想入力 (キーボード + ポインタ)。1 本の seat デバイスを保ったまま stdin の行を順に流す。
//! キーマップは標準 (us) で、本物の evdev キーコードを送る (物理キーで照合するアプリに届く)。
//! `text` は I240.. を一時的にその文字の keysym へ差し替えて打つ (かなの歌詞用)。
//!
//! 行: abs X Y | down B | up B | click B | wheel DY | key NAME [shift|ctrl|alt]... | hold MODS | release | text STR | sleep MS
//!
//! Wayland (wlr virtual pointer / virtual keyboard) を使う。

use std::io::{BufRead, Seek, Write};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_output, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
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
        (): &(),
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
delegate_noop!(St: ZwpVirtualKeyboardManagerV1);
delegate_noop!(St: ZwpVirtualKeyboardV1);

const SLOT0: u32 = 240; // xkb keycode (evdev + 8)

fn evdev(name: &str) -> Option<u32> {
    let letters = "qwertyuiop";
    let row2 = "asdfghjkl";
    let row3 = "zxcvbnm";
    let n = name.to_ascii_lowercase();
    if n.len() == 1 {
        let c = n.chars().next()?;
        if let Some(i) = letters.find(c) {
            return Some(16 + i as u32);
        }
        if let Some(i) = row2.find(c) {
            return Some(30 + i as u32);
        }
        if let Some(i) = row3.find(c) {
            return Some(44 + i as u32);
        }
        if let Some(d) = c.to_digit(10) {
            return Some(if d == 0 { 11 } else { 1 + d });
        }
    }
    if let Some(f) = n.strip_prefix('f').and_then(|s| s.parse::<u32>().ok()) {
        return Some(match f {
            1..=10 => 58 + f,
            11 => 87,
            12 => 88,
            _ => return None,
        });
    }
    Some(match n.as_str() {
        "esc" | "escape" => 1,
        "backspace" => 14,
        "tab" => 15,
        "enter" | "return" => 28,
        "space" => 57,
        "home" => 102,
        "up" => 103,
        "left" => 105,
        "right" => 106,
        "end" => 107,
        "down" => 108,
        "delete" => 111,
        "insert" => 110,
        "minus" => 12,
        "equal" => 13,
        "slash" => 53,
        _ => return None,
    })
}

fn mods_mask(words: &[&str]) -> u32 {
    words.iter().fold(0, |m, w| {
        m | match *w {
            "shift" => 1,
            "ctrl" => 4,
            "alt" => 8,
            _ => 0,
        }
    })
}

/// 修飾キーの evdev キーコード。
fn mod_key(word: &str) -> Option<u32> {
    match word {
        "ctrl" => Some(29),
        "shift" => Some(42),
        "alt" => Some(56),
        _ => None,
    }
}

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Dev {
    conn: Connection,
    queue: EventQueue<St>,
    st: St,
    ptr: ZwlrVirtualPointerV1,
    kb: ZwpVirtualKeyboardV1,
    base_keymap: String,
    size: (u32, u32),
    t0: Instant,
    held: u32,
}

impl Dev {
    fn ms(&self) -> u32 {
        self.t0.elapsed().as_millis() as u32
    }

    fn pause(&self, ms: u64) -> Res {
        self.conn.flush()?;
        std::thread::sleep(Duration::from_millis(ms));
        Ok(())
    }

    /// 基本のキーマップの I240.. を `text` の各文字の keysym に差し替えて送る。
    fn upload_keymap(&self, text: &str) -> Res {
        let mut map = self.base_keymap.clone();
        for (i, c) in text.chars().enumerate() {
            let code = SLOT0 + i as u32;
            let start = map
                .find(&format!("key <I{code}>"))
                .ok_or("slot not in keymap")?;
            let end = start + map[start..].find('\n').ok_or("keymap line has no end")?;
            map.replace_range(
                start..end,
                &format!("key <I{code}> {{ [ U{:04X} ] }};", c as u32),
            );
        }
        let mut f = tempfile()?;
        f.write_all(map.as_bytes())?;
        f.write_all(&[0])?;
        f.flush()?;
        f.rewind()?;
        self.kb.keymap(1, f.as_fd(), (map.len() + 1) as u32);
        Ok(())
    }

    fn press(&self, code: u32) {
        self.kb.key(self.ms(), code, 1);
        self.kb.key(self.ms(), code, 0);
    }

    fn button(&self, op: &str, b: u32) -> Res {
        if op != "up" {
            self.ptr
                .button(self.ms(), b, wl_pointer::ButtonState::Pressed);
            self.ptr.frame();
        }
        if op == "click" {
            self.pause(40)?;
        }
        if op != "down" {
            self.ptr
                .button(self.ms(), b, wl_pointer::ButtonState::Released);
            self.ptr.frame();
        }
        Ok(())
    }

    fn key(&self, rest: &[&str]) -> Res {
        let code = evdev(rest.first().ok_or("key name")?).ok_or("unknown key")?;
        let mod_keys: Vec<u32> = rest[1..].iter().filter_map(|w| mod_key(w)).collect();
        for &k in &mod_keys {
            self.kb.key(self.ms(), k, 1);
        }
        self.kb
            .modifiers(mods_mask(&rest[1..]) | self.held, 0, 0, 0);
        self.pause(30)?;
        self.press(code);
        self.pause(30)?;
        for &k in mod_keys.iter().rev() {
            self.kb.key(self.ms(), k, 0);
        }
        self.kb.modifiers(self.held, 0, 0, 0);
        Ok(())
    }

    fn text(&mut self, text: &str) -> Res {
        self.upload_keymap(text)?;
        self.queue.roundtrip(&mut self.st)?;
        std::thread::sleep(Duration::from_millis(50));
        for i in 0..text.chars().count() {
            self.press(SLOT0 + i as u32 - 8);
            self.pause(60)?;
        }
        self.upload_keymap("")
    }

    fn hold(&mut self, mods: &[&str]) {
        self.held = mods_mask(mods);
        for k in mods.iter().filter_map(|w| mod_key(w)) {
            self.kb.key(self.ms(), k, 1);
        }
        self.kb.modifiers(self.held, 0, 0, 0);
    }

    fn release(&mut self) {
        for (k, bit) in [(29u32, 4u32), (42, 1), (56, 8)] {
            if self.held & bit != 0 {
                self.kb.key(self.ms(), k, 0);
            }
        }
        self.held = 0;
        self.kb.modifiers(0, 0, 0, 0);
    }

    /// 1 行 = 1 操作。終わったら compositor と往復してから返す。
    fn exec(&mut self, line: &str) -> Res {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((&op, rest)) = words.split_first() else {
            return Ok(());
        };
        let num = |i: usize| -> Res<i64> { Ok(rest.get(i).ok_or("missing arg")?.parse()?) };
        match op {
            "abs" => {
                let (w, h) = self.size;
                self.ptr
                    .motion_absolute(self.ms(), num(0)? as u32, num(1)? as u32, w, h);
                self.ptr.frame();
            }
            "down" | "up" | "click" => self.button(op, num(0)? as u32)?,
            "wheel" => {
                let dy = num(0)? as f64;
                self.ptr.axis_source(wl_pointer::AxisSource::Wheel);
                self.ptr
                    .axis(self.ms(), wl_pointer::Axis::VerticalScroll, dy * 15.0);
                self.ptr.axis_discrete(
                    self.ms(),
                    wl_pointer::Axis::VerticalScroll,
                    dy * 15.0,
                    dy as i32,
                );
                self.ptr.frame();
            }
            "hold" => self.hold(rest),
            "release" => self.release(),
            "key" => self.key(rest)?,
            "text" => self.text(line.split_once(' ').map_or("", |(_, t)| t))?,
            "sleep" => self.pause(num(0)? as u64)?,
            other => eprintln!("vinput: unknown op {other}"),
        }
        self.queue.roundtrip(&mut self.st)?;
        Ok(())
    }
}

fn main() -> Res {
    let base_keymap =
        std::fs::read_to_string(std::env::args().nth(1).ok_or("usage: vinput <us.xkb>")?)?;
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<St>(&conn)?;
    let qh = queue.handle();
    let mut st = St::default();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ())?;
    let output: wl_output::WlOutput = globals.bind(&qh, 1..=2, ())?;
    let pmgr: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 2..=2, ())?;
    let kmgr: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ())?;
    queue.roundtrip(&mut st)?;
    let (w, h) = st.size.ok_or("output size unknown")?;
    let ptr = pmgr.create_virtual_pointer_with_output(Some(&seat), Some(&output), &qh, ());
    let kb = kmgr.create_virtual_keyboard(&seat, &qh, ());
    let mut dev = Dev {
        conn,
        queue,
        st,
        ptr,
        kb,
        base_keymap,
        size: (u32::try_from(w)?, u32::try_from(h)?),
        t0: Instant::now(),
        held: 0,
    };
    dev.upload_keymap("")?;
    dev.queue.roundtrip(&mut dev.st)?;
    std::thread::sleep(Duration::from_millis(300));
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        dev.exec(&line)?;
        println!("ok {line}");
        std::io::stdout().flush()?;
    }
    Ok(())
}

fn tempfile() -> std::io::Result<std::fs::File> {
    let p = std::env::temp_dir().join(format!("vinput-keymap-{}", std::process::id()));
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&p)?;
    std::fs::remove_file(&p)?;
    Ok(f)
}
