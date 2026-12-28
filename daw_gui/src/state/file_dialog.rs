//! 1 つずつ開くファイル選択の「返事待ち」。選択の画面は別スレッドで開き、答えは event で返る。
//!
//! 画面を出す OS 側のプログラム (portal) が選択の途中で落ちると、答えは永久に届かない (`rfd` は portal の消滅を
//! 見ていない)。待っている間にもう一度押したら 1 回目は知らせ、次は開き直す。答えは番号で見分け、
//! 開き直す前の画面から届いたものは使わない。

use common::protocol::ProjectKey;

/// 待っている間にもう一度押したときの知らせ。
pub const STILL_OPEN: &str = "保存先を選ぶ画面が開いたままです。見当たらなければ、もう一度押すと開き直します";

/// 選択を開いたときのタブと曲。答えはこれにだけ使う (`handler::file_dialog`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogOwner {
    pub project: ProjectKey,
    /// タブの中で別の曲を開くと変わる (`SongDoc::id_session`)。
    pub document: u64,
}

/// ファイル選択 1 種類ぶんの返事待ち。`T` = 誰のために開いたか。
#[derive(Debug)]
pub struct DialogSlot<T> {
    waiting: Option<Waiting<T>>,
    last_request: u64,
}

#[derive(Debug)]
struct Waiting<T> {
    request: u64,
    owner: T,
    /// 開いたままだと知らせた (次に押したら開き直す)。
    told: bool,
}

impl<T> Default for DialogSlot<T> {
    fn default() -> Self {
        Self { waiting: None, last_request: 0 }
    }
}

impl<T> DialogSlot<T> {
    /// 選択を開く操作が押された。開いてよければその要求の番号、開いたままだと `status` に知らせたら `None`。
    pub fn press(&mut self, owner: T, status: &mut String) -> Option<u64> {
        if self.tell_still_open(status) {
            return None;
        }
        self.last_request += 1;
        self.waiting = Some(Waiting { request: self.last_request, owner, told: false });
        Some(self.last_request)
    }

    /// 待っていて、まだ知らせていなければ `status` に知らせて `true`。
    pub fn tell_still_open(&mut self, status: &mut String) -> bool {
        let tell = self.waiting.as_mut().is_some_and(|w| !std::mem::replace(&mut w.told, true));
        if tell {
            *status = STILL_OPEN.into();
        }
        tell
    }

    /// 待っている要求 `request` の持ち主 (待ちは終えない)。`None` = もう使わない画面の要求。
    #[must_use]
    pub fn owner_of(&self, request: u64) -> Option<&T> {
        self.waiting.as_ref().filter(|w| w.request == request).map(|w| &w.owner)
    }

    /// 答えが届いた。待っている要求の答えなら待ちを終えて持ち主を返す。`None` = もう使わない画面の答え。
    pub fn answer(&mut self, request: u64) -> Option<T> {
        self.waiting.take_if(|w| w.request == request).map(|w| w.owner)
    }

}

impl<T: PartialEq> DialogSlot<T> {
    #[must_use]
    pub fn waiting_for(&self, owner: &T) -> bool {
        self.waiting.as_ref().is_some_and(|w| w.owner == *owner)
    }

    /// `owner` のための答えを待つのをやめる (後から届いても使わない)。
    pub fn abandon(&mut self, owner: &T) {
        self.waiting.take_if(|w| w.owner == *owner);
    }
}
