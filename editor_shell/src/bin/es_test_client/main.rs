//! editor_shell の試験用 X client (`make test-wayland` と手での確認用)。既知の色の窓を出し、届いた入力を
//! 1 行ずつ stdout に書く: `MAPPED <xid>` / `BUTTON <x> <y>` / `KEY <xid> <keycode>` / `DELETE` / `POPUP <xid>`。
//!
//! ```text
//! es_test_client [--size WxH] [--color RRGGBB] [--title <s>] [--title-nul] [--title-long]
//!                [--fixed] [--popup X,Y,W,H[,RRGGBB]]... [--menu] [--popup-after-ms N]
//!                [--knob] [--animate]
//!                [--unmap-popups-after-ms N] [--exit-after-ms N] [--xdnd-target | --xdnd-reject] [--child-of WM_CLASS]
//!                [--ime X,Y]
//! ```
//! `--popup` は toplevel の左上からの位置に override-redirect の窓を出す (2 つ目以降は 1 つ前の popup の上に重なる
//! 位置に置けば cascade になる)。`--unmap-popups-after-ms` は popup を作った順 (下から) に N ms おきに unmap する
//! (上に子が載ったまま親を下ろす = popup の木の規則 1 の試験)。`--exit-after-ms` は N ms 後に自分で終わる。
//! `--knob` は窓全体を無限ドラッグのつまみにする (`TURN <dx> <dy>`)。`--animate` は 20 ms ごとに色を変え続ける。
//! `--menu` は popup を LSP Plugins のメニューと同じ形にする: override-redirect ではない managed 窓で、
//! _NET_WM_WINDOW_TYPE = NORMAL, MENU, POPUP_MENU、WM_TRANSIENT_FOR = 1 つ前の窓 (最初は toplevel)、大きさ固定。

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod knob;
#[cfg(target_os = "linux")]
mod xdnd;

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;

    use x11rb::connection::Connection;
    use x11rb::properties::{WmSizeHints, WmSizeHintsSpecification};
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        AtomEnum, ChangeWindowAttributesAux, ConnectionExt, ConfigureWindowAux, CreateWindowAux, EventMask, PropMode, Window, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    struct Args {
        size: (u16, u16),
        color: u32,
        title: Vec<u8>,
        fixed: bool,
        menu: bool,
        knob: bool,
        animate: bool,
        popups: Vec<(i16, i16, u16, u16, u32)>,
        popup_after_ms: u64,
        unmap_popups_after_ms: Option<u64>,
        exit_after_ms: Option<u64>,
        /// XDND の受け手 (Some(true) = 受ける、Some(false) = 拒む)。
        xdnd: Option<bool>,
        /// クリックされるたびに、fcitx5 の変換の窓の役をここに出し直し、少し後の実際の位置を書く (窓の左上から)。
        ime: Option<(i16, i16)>,
        /// この WM_CLASS の窓の子として出す (ホストの窓に埋め込まれたプラグインの画面の役)。
        child_of: Option<String>,
    }

    fn parse() -> Args {
        let mut a = Args {
            size: (400, 300),
            color: 0x3366cc,
            title: b"es_test_client".to_vec(),
            fixed: false,
            menu: false,
            knob: false,
            animate: false,
            popups: Vec::new(),
            popup_after_ms: 300,
            unmap_popups_after_ms: None,
            exit_after_ms: None,
            xdnd: None,
            child_of: None,
            ime: None,
        };
        let mut it = std::env::args().skip(1);
        while let Some(k) = it.next() {
            match k.as_str() {
                "--size" => {
                    let v = it.next().unwrap_or_default();
                    let (w, h) = v.split_once('x').expect("--size WxH");
                    a.size = (w.parse().unwrap(), h.parse().unwrap());
                }
                "--color" => {
                    a.color = u32::from_str_radix(&it.next().unwrap_or_default(), 16).unwrap()
                }
                "--title" => a.title = it.next().unwrap_or_default().into_bytes(),
                "--title-nul" => a.title = b"before\0after".to_vec(),
                "--title-long" => a.title = vec![b'L'; 8192],
                "--fixed" => a.fixed = true,
                "--menu" => a.menu = true,
                "--knob" => a.knob = true,
                "--animate" => a.animate = true,
                "--child-of" => a.child_of = it.next(),
                "--ime" => {
                    let v = it.next().unwrap_or_default();
                    let (x, y) = v.split_once(',').expect("--ime X,Y");
                    a.ime = Some((x.parse().unwrap(), y.parse().unwrap()));
                }
                "--xdnd-target" => a.xdnd = Some(true),
                "--xdnd-reject" => a.xdnd = Some(false),
                "--popup-after-ms" => {
                    a.popup_after_ms = it.next().unwrap_or_default().parse().unwrap()
                }
                "--unmap-popups-after-ms" => {
                    a.unmap_popups_after_ms = Some(it.next().unwrap_or_default().parse().unwrap())
                }
                "--exit-after-ms" => {
                    a.exit_after_ms = Some(it.next().unwrap_or_default().parse().unwrap())
                }
                "--popup" => {
                    let v = it.next().unwrap_or_default();
                    let p: Vec<&str> = v.split(',').collect();
                    let color = p
                        .get(4)
                        .map(|c| u32::from_str_radix(c, 16).unwrap())
                        .unwrap_or(0xcc3333);
                    a.popups.push((
                        p[0].parse().unwrap(),
                        p[1].parse().unwrap(),
                        p[2].parse().unwrap(),
                        p[3].parse().unwrap(),
                        color,
                    ));
                }
                other => panic!("unknown arg {other}"),
            }
        }
        a
    }

    pub(crate) fn say(line: String) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }

    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        let args = parse();
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = &conn.setup().roots[screen_num];
        let parent = match &args.child_of {
            Some(class) => find_by_class(&conn, screen.root, class)?.ok_or("親の窓が無い")?,
            None => screen.root,
        };
        let win = conn.generate_id()?;
        let mask = EventMask::EXPOSURE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::KEY_PRESS
            | EventMask::STRUCTURE_NOTIFY;
        let aux = CreateWindowAux::new()
            .background_pixel(args.color)
            .event_mask(mask);
        conn.create_window(
            0,
            win,
            parent,
            0,
            0,
            args.size.0,
            args.size.1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &aux,
        )?;
        let net_wm_name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
        let utf8 = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
        conn.change_property8(PropMode::REPLACE, win, net_wm_name, utf8, &args.title)?;
        conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            &args.title,
        )?;
        let protocols = conn.intern_atom(false, b"WM_PROTOCOLS")?.reply()?.atom;
        let delete = conn.intern_atom(false, b"WM_DELETE_WINDOW")?.reply()?.atom;
        conn.change_property32(PropMode::REPLACE, win, protocols, AtomEnum::ATOM, &[delete])?;
        if args.fixed {
            fix_size(&conn, win, args.size)?;
        }
        let mut xdnd = args
            .xdnd
            .map(|accept| crate::xdnd::Target::new(&conn, win, accept))
            .transpose()?;
        let mut knob = args.knob.then(|| crate::knob::Knob::new(&conn, win)).transpose()?;
        conn.map_window(win)?;
        conn.flush()?;
        let mut mapped = false;
        let mut ime = None;
        let mut drawn = 0u32;
        loop {
            let ev = if args.animate {
                match conn.poll_for_event()? {
                    Some(ev) => ev,
                    None => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        drawn += 1;
                        let color = ChangeWindowAttributesAux::new().background_pixel((drawn * 4) & 0xff);
                        conn.change_window_attributes(win, &color)?;
                        conn.clear_area(false, win, 0, 0, 0, 0)?;
                        conn.flush()?;
                        continue;
                    }
                }
            } else {
                conn.wait_for_event()?
            };
            if let Some(t) = &mut xdnd
                && t.handle(&conn, &ev)?
            {
                continue;
            }
            match ev {
                Event::MapNotify(e) if e.window == win && !mapped => {
                    mapped = true;
                    say(format!("MAPPED {win}"));
                    if !after_mapped(&conn, screen.root, win, &args)? {
                        return Ok(());
                    }
                }
                Event::ButtonPress(e) => {
                    if let Some(k) = &mut knob {
                        k.press(&conn, &e)?;
                    }
                    say(format!("BUTTON {} {} {}", e.event, e.event_x, e.event_y));
                    if let Some(at) = args.ime {
                        show_ime(&conn, screen.root, win, at, &mut ime)?;
                    }
                }
                Event::ButtonRelease(_) => {
                    if let Some(k) = &mut knob {
                        k.release(&conn)?;
                    }
                }
                Event::MotionNotify(e) => {
                    if let Some(k) = &mut knob {
                        k.motion(&conn, &e)?;
                    }
                }
                Event::KeyPress(e) => say(format!("KEY {} {} {}", e.event, u16::from(e.state), e.detail)),
                Event::ClientMessage(e)
                    if e.type_ == protocols && e.data.as_data32()[0] == delete =>
                {
                    say("DELETE".into());
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// `root` の子孫から、WM_CLASS の名前のどれかが `class` の窓を探す。
    fn find_by_class(
        conn: &impl Connection,
        root: Window,
        class: &str,
    ) -> Result<Option<Window>, Box<dyn std::error::Error>> {
        let mut queue = vec![root];
        while let Some(w) = queue.pop() {
            let prop = conn
                .get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?
                .reply()?;
            if prop
                .value
                .split(|&b| b == 0)
                .any(|name| name == class.as_bytes())
            {
                return Ok(Some(w));
            }
            queue.extend(conn.query_tree(w)?.reply()?.children);
        }
        Ok(None)
    }

    fn fix_size(
        conn: &impl Connection,
        win: Window,
        size: (u16, u16),
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut hints = WmSizeHints::new();
        let (w, h) = (i32::from(size.0), i32::from(size.1));
        hints.min_size = Some((w, h));
        hints.max_size = Some((w, h));
        hints.size = Some((WmSizeHintsSpecification::ProgramSpecified, w, h));
        hints.set_normal_hints(conn, win)?;
        Ok(())
    }

    /// `--menu` の窓の属性 (LSP Plugins のメニューを xprop で読んだもの)。
    fn make_menu(
        conn: &impl Connection,
        id: Window,
        transient_for: Window,
        size: (u16, u16),
    ) -> Result<(), Box<dyn std::error::Error>> {
        let atom = |n: &[u8]| -> Result<u32, Box<dyn std::error::Error>> {
            Ok(conn.intern_atom(false, n)?.reply()?.atom)
        };
        let types = [
            atom(b"_NET_WM_WINDOW_TYPE_NORMAL")?,
            atom(b"_NET_WM_WINDOW_TYPE_MENU")?,
            atom(b"_NET_WM_WINDOW_TYPE_POPUP_MENU")?,
        ];
        conn.change_property32(
            PropMode::REPLACE,
            id,
            atom(b"_NET_WM_WINDOW_TYPE")?,
            AtomEnum::ATOM,
            &types,
        )?;
        conn.change_property32(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            &[transient_for],
        )?;
        fix_size(conn, id, size)
    }

    /// map の後の台本 (popup を出す → 指定があれば下ろす → 指定があれば終わる)。続けるなら true。
    fn after_mapped(
        conn: &impl Connection,
        root: Window,
        win: Window,
        args: &Args,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        std::thread::sleep(std::time::Duration::from_millis(args.popup_after_ms));
        let popups = show_popups(conn, root, win, args)?;
        if let Some(ms) = args.unmap_popups_after_ms {
            for p in popups {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                conn.unmap_window(p)?;
                conn.flush()?;
                say(format!("UNMAPPED {p}"));
            }
        }
        let Some(ms) = args.exit_after_ms else {
            return Ok(true);
        };
        std::thread::sleep(std::time::Duration::from_millis(ms));
        say("EXIT".into());
        Ok(false)
    }

    /// 変換の窓を `at` に出す。もう出ていれば、打ったときと同じく `at` へ動かし直す。
    fn show_ime(
        conn: &impl Connection,
        root: Window,
        win: Window,
        at: (i16, i16),
        ime: &mut Option<Window>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let origin = conn.translate_coordinates(win, root, 0, 0)?.reply()?;
        let (x, y) = (origin.dst_x + at.0, origin.dst_y + at.1);
        let id = match *ime {
            Some(id) => {
                conn.configure_window(id, &ConfigureWindowAux::new().x(i32::from(x)).y(i32::from(y)))?;
                id
            }
            None => {
                let id = *ime.insert(conn.generate_id()?);
                let aux = CreateWindowAux::new().background_pixel(0xffcc00).override_redirect(1);
                conn.create_window(0, id, root, x, y, 100, 30, 0, WindowClass::INPUT_OUTPUT, 0, &aux)?;
                conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, b"fcitx\0fcitx\0")?;
                conn.map_window(id)?;
                id
            }
        };
        conn.flush()?;
        std::thread::sleep(std::time::Duration::from_millis(300));
        let now = conn.translate_coordinates(id, win, 0, 0)?.reply()?;
        say(format!("IME {} {}", now.dst_x, now.dst_y));
        Ok(())
    }

    fn show_popups(
        conn: &impl Connection,
        root: Window,
        win: Window,
        args: &Args,
    ) -> Result<Vec<Window>, Box<dyn std::error::Error>> {
        let origin = conn.translate_coordinates(win, root, 0, 0)?.reply()?;
        let mut ids = Vec::new();
        for &(x, y, w, h, color) in &args.popups {
            let id = conn.generate_id()?;
            let aux = CreateWindowAux::new()
                .background_pixel(color)
                .override_redirect(u32::from(!args.menu))
                .event_mask(EventMask::BUTTON_PRESS | EventMask::EXPOSURE);
            let (rx, ry) = (origin.dst_x + x, origin.dst_y + y);
            conn.create_window(
                0,
                id,
                root,
                rx,
                ry,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )?;
            if args.menu {
                make_menu(conn, id, ids.last().copied().unwrap_or(win), (w, h))?;
            }
            conn.map_window(id)?;
            conn.flush()?;
            say(format!("POPUP {id}"));
            ids.push(id);
            std::thread::sleep(std::time::Duration::from_millis(args.popup_after_ms));
        }
        Ok(ids)
    }
}
