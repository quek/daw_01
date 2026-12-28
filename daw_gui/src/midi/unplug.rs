//! 抜けたポートの記録。
//!
//! 列挙だけでは「前の列挙の後に抜いて、すぐ挿し直した」が分からない: ALSA の番号は空いた所から使うので、名前も番号も
//! 同じポートが戻ってくる。古い接続は購読が切れて何も届かず、送信も失敗しない。ALSA の sequencer は、消えたポートと
//! client を System:Announce に流すので、列挙の前にそれを読む。

use std::collections::HashSet;

use alsa::Direction;
use alsa::seq::{Addr, EventType, PortCap, PortSubscribe, PortType, Seq};

/// System:Announce を購読したもの。
pub(super) struct UnplugWatch {
    seq: Seq,
}

/// 前に読んでから消えたもの。
#[derive(Debug, Default)]
pub(super) struct Unplugged {
    clients: HashSet<i32>,
    ports: HashSet<Addr>,
    /// 知らせを取りこぼした。どれが消えたか分からないので、全部消えたとみなす。
    lost_track: bool,
}

impl Unplugged {
    /// `name` のポートが消えたか。midir は名前の末尾に ALSA の番号 (`client:port`) を付ける。
    pub(super) fn contains(&self, name: &str) -> bool {
        let addr = name.rsplit(' ').next().and_then(|addr| addr.parse::<Addr>().ok());
        debug_assert!(addr.is_some(), "midir のポート名の末尾が `client:port` でない: {name}");
        self.lost_track || addr.is_some_and(|a| self.clients.contains(&a.client) || self.ports.contains(&a))
    }
}

impl UnplugWatch {
    pub(super) fn open() -> alsa::Result<Self> {
        let seq = Seq::open(None, Some(Direction::Capture), true)?;
        seq.set_client_name(c"daw_01-unplug")?;
        // 要る知らせだけ受ける (alsa crate の知らない種類が来ると、読むのがそこで止まる)。
        for kind in [EventType::ClientExit, EventType::PortExit] {
            seq.set_client_event_filter(kind as i32)?;
        }
        // 自分で購読するだけなので、他のアプリからつなげる口 (SUBS_WRITE) にはしない。
        let port = seq.create_simple_port(c"unplug", PortCap::WRITE | PortCap::NO_EXPORT, PortType::APPLICATION)?;
        let sub = PortSubscribe::empty()?;
        sub.set_sender(Addr::system_announce());
        sub.set_dest(Addr { client: seq.client_id()?, port });
        seq.subscribe_port(&sub)?;
        Ok(Self { seq })
    }

    /// 前に呼んでから消えたものを全部読む (待たない)。
    pub(super) fn take(&self) -> Unplugged {
        let mut gone = Unplugged::default();
        let mut input = self.seq.input();
        loop {
            match input.event_input() {
                Ok(ev) => match (ev.get_type(), ev.get_data::<Addr>()) {
                    (EventType::ClientExit, Some(addr)) => {
                        gone.clients.insert(addr.client);
                    }
                    (EventType::PortExit, Some(addr)) => {
                        gone.ports.insert(addr);
                    }
                    _ => {}
                },
                // 受信の溜まりがあふれて、いくつか捨てられた。続きは読める。
                Err(e) if e.errno() == libc::ENOSPC => gone.lost_track = true,
                Err(e) => {
                    if e.errno() != libc::EAGAIN {
                        tracing::warn!(error = %e, "failed to read ALSA announcements");
                    }
                    return gone;
                }
            }
        }
    }
}
