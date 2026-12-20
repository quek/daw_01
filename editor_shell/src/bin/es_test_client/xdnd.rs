//! XDND の受け手 (`--xdnd-target` / `--xdnd-reject`)。届いたものを 1 行ずつ書く:
//! `XDND_ENTER <mime,...>` / `XDND_POSITION <root_x> <root_y>` / `XDND_LEAVE` / `DROP <受けた中身>` / `XDND_DROP_REJECTED`。
//! `--xdnd-reject` は XdndStatus で受けない (accept bit 0、action None) と返し、drop には受けずに XdndFinished を返す。

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, PropMode, Window,
};
use x11rb::wrapper::ConnectionExt as _;

use crate::linux::say;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub struct Target {
    win: Window,
    accept: bool,
    source: Option<Window>,
    aware: Atom,
    enter: Atom,
    position: Atom,
    status: Atom,
    leave: Atom,
    drop: Atom,
    finished: Atom,
    selection: Atom,
    type_list: Atom,
    copy: Atom,
    uri_list: Atom,
    prop: Atom,
}

fn atom(conn: &impl Connection, name: &str) -> Res<Atom> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

fn atom_name(conn: &impl Connection, a: Atom) -> String {
    conn.get_atom_name(a)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| String::from_utf8_lossy(&r.name).into_owned())
        .unwrap_or_default()
}

impl Target {
    pub fn new(conn: &impl Connection, win: Window, accept: bool) -> Res<Self> {
        let t = Self {
            win,
            accept,
            source: None,
            aware: atom(conn, "XdndAware")?,
            enter: atom(conn, "XdndEnter")?,
            position: atom(conn, "XdndPosition")?,
            status: atom(conn, "XdndStatus")?,
            leave: atom(conn, "XdndLeave")?,
            drop: atom(conn, "XdndDrop")?,
            finished: atom(conn, "XdndFinished")?,
            selection: atom(conn, "XdndSelection")?,
            type_list: atom(conn, "XdndTypeList")?,
            copy: atom(conn, "XdndActionCopy")?,
            uri_list: atom(conn, "text/uri-list")?,
            prop: atom(conn, "ES_DROP")?,
        };
        conn.change_property32(PropMode::REPLACE, win, t.aware, AtomEnum::ATOM, &[5])?;
        Ok(t)
    }

    fn send(&self, conn: &impl Connection, kind: Atom, data: [u32; 5]) -> Res<()> {
        let Some(source) = self.source else {
            return Ok(());
        };
        conn.send_event(
            false,
            source,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(32, source, kind, data),
        )?;
        conn.flush()?;
        Ok(())
    }

    fn mimes(&self, conn: &impl Connection, data: [u32; 5]) -> Res<Vec<String>> {
        let atoms: Vec<Atom> = if data[1] & 1 == 0 {
            data[2..5].iter().copied().filter(|a| *a != 0).collect()
        } else {
            let reply = conn
                .get_property(false, data[0], self.type_list, AtomEnum::ATOM, 0, 1024)?
                .reply()?;
            reply.value32().map(Iterator::collect).unwrap_or_default()
        };
        Ok(atoms.into_iter().map(|a| atom_name(conn, a)).collect())
    }

    /// XDND の event なら処理して true。
    pub fn handle(&mut self, conn: &impl Connection, ev: &Event) -> Res<bool> {
        match ev {
            Event::ClientMessage(e) if e.window == self.win => {
                self.client_message(conn, e.type_, e.data.as_data32())
            }
            Event::SelectionNotify(e)
                if e.requestor == self.win && e.selection == self.selection =>
            {
                let reply = conn
                    .get_property(true, self.win, self.prop, AtomEnum::ANY, 0, 1 << 20)?
                    .reply()?;
                say(format!(
                    "DROP {}",
                    String::from_utf8_lossy(&reply.value).trim_end()
                ));
                self.send(conn, self.finished, [self.win, 1, self.copy, 0, 0])?;
                self.source = None;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// XDND の ClientMessage (enter / position / leave / drop) なら処理して true。
    fn client_message(&mut self, conn: &impl Connection, type_: u32, data: [u32; 5]) -> Res<bool> {
        if type_ == self.enter {
            self.source = Some(data[0]);
            say(format!("XDND_ENTER {}", self.mimes(conn, data)?.join(",")));
        } else if type_ == self.position {
            say(format!(
                "XDND_POSITION {} {}",
                data[2] >> 16,
                data[2] & 0xffff
            ));
            let (bit, action) = if self.accept { (1, self.copy) } else { (0, 0) };
            self.send(conn, self.status, [self.win, bit, 0, 0, action])?;
        } else if type_ == self.leave {
            say("XDND_LEAVE".into());
            self.source = None;
        } else if type_ == self.drop {
            if self.accept {
                conn.convert_selection(
                    self.win,
                    self.selection,
                    self.uri_list,
                    self.prop,
                    data[2],
                )?;
                conn.flush()?;
            } else {
                say("XDND_DROP_REJECTED".into());
                self.send(conn, self.finished, [self.win, 0, 0, 0, 0])?;
                self.source = None;
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}
