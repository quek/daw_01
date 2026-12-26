//! 無限ドラッグのつまみ (`--knob`): 押している間カーソルを隠し、動くたびに `XWarpPointer` で押した所へ戻して、動いた量を
//! 足す (VCV Rack などのつまみと同じ仕組み)。離すと `TURN <dx> <dy>` を書く。

use x11rb::connection::Connection;
use x11rb::errors::ReplyOrIdError;
use x11rb::protocol::xproto::{
    ButtonPressEvent, ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, Cursor, MotionNotifyEvent, Window,
};

pub struct Knob {
    window: Window,
    hidden: Cursor,
    held: Option<Held>,
}

/// 押している間。
struct Held {
    /// 押した位置 (ここへ戻し続ける)。
    at: (i16, i16),
    /// 最後に見た位置。戻す要求が効く前の動きも届くので、量は `at` からでなくここから測る (GLFW と同じ)。
    last: (i16, i16),
    total: (i32, i32),
}

impl Knob {
    pub fn new(conn: &impl Connection, window: Window) -> Result<Self, ReplyOrIdError> {
        let (pixmap, gc, hidden) = (conn.generate_id()?, conn.generate_id()?, conn.generate_id()?);
        conn.create_pixmap(1, pixmap, window, 1, 1)?;
        conn.create_gc(gc, pixmap, &CreateGCAux::new().foreground(0))?;
        conn.poly_point(x11rb::protocol::xproto::CoordMode::ORIGIN, pixmap, gc, &[Default::default()])?;
        conn.create_cursor(hidden, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0)?;
        Ok(Self { window, hidden, held: None })
    }

    pub fn press(&mut self, conn: &impl Connection, e: &ButtonPressEvent) -> Result<(), ReplyOrIdError> {
        self.held = Some(Held { at: (e.event_x, e.event_y), last: (e.event_x, e.event_y), total: (0, 0) });
        conn.change_window_attributes(self.window, &ChangeWindowAttributesAux::new().cursor(self.hidden))?;
        self.back(conn)
    }

    pub fn motion(&mut self, conn: &impl Connection, e: &MotionNotifyEvent) -> Result<(), ReplyOrIdError> {
        let Some(h) = &mut self.held else { return Ok(()) };
        let now = (e.event_x, e.event_y);
        let last = std::mem::replace(&mut h.last, now);
        if now == h.at {
            return Ok(());
        }
        h.total.0 += i32::from(now.0 - last.0);
        h.total.1 += i32::from(now.1 - last.1);
        self.back(conn)
    }

    pub fn release(&mut self, conn: &impl Connection) -> Result<(), ReplyOrIdError> {
        if let Some(Held { total: (dx, dy), .. }) = self.held.take() {
            conn.change_window_attributes(self.window, &ChangeWindowAttributesAux::new().cursor(x11rb::NONE))?;
            conn.flush()?;
            crate::linux::say(format!("TURN {dx} {dy}"));
        }
        Ok(())
    }

    fn back(&self, conn: &impl Connection) -> Result<(), ReplyOrIdError> {
        if let Some(Held { at: (x, y), .. }) = self.held {
            conn.warp_pointer(x11rb::NONE, self.window, 0, 0, 0, 0, x, y)?;
            conn.flush()?;
        }
        Ok(())
    }
}
