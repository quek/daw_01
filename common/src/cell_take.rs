//! セルへの録音 (`docs/plan_session_cell_recording.md`) の wire 型。
//!
//! 録る場所・押した意味・MIDI の中身は daw_gui が持ち、いつ始まりいつ終わるかは engine が決める。engine が返すのは
//! 「始まりからこの拍が、この時刻に聞こえた」という印 ([`CellTakeMark`]) の列で、GUI は弾いた時刻をこれで拍に直す。

use bincode::{Decode, Encode};

/// 同時に動かせるセルの録音の数 (project ごと。始まり待ち・録音中・終わりの知らせ待ちを合わせて)。
pub const MAX_CELL_TAKES: usize = 32;
/// 1 回の録音の長さの上限 (秒)。越える前の最後の小節の区切りで、自動で終えてループに移る。
pub const MAX_CELL_TAKE_SECS: u32 = 30 * 60;

/// 録音 1 つの指示。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct CellTakeRequest {
    /// GUI が振る通し番号。
    pub take_id: u64,
    pub track_id: u32,
    /// 出来上がるセルの `clip.id`。
    pub clip_id: u32,
}

/// 録音の中の 1 点。隣り合う 2 つの間は、拍も録ったフレームも時刻に対して直線。
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub struct CellTakeMark {
    /// 録音の始まりからの拍。
    pub beat: f64,
    /// 録音の始まりから、曲が実際に出たフレーム数。曲が止まっていた間は進まない。
    pub frame: u64,
    /// その拍が聞こえた時刻 ([`crate::mono_time::now_ns`])。
    pub heard_ns: u64,
}

/// 録音中の途中経過。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct CellTakeProgress {
    pub take_id: u64,
    /// `marks` が印の列の何番目からか。ここから後ろは `marks` で置き換える (直前の印の時刻は、後から分かった値で直ることがある)。
    pub from: u32,
    pub marks: Vec<CellTakeMark>,
}

/// 録音の終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub enum CellTakeEnd {
    /// 小節の区切りで終わり、そのままループに移った。
    Looped { length_beats: f64 },
    /// ほかの操作か停止で終わった。長さは録れた所まで。
    Closed { length_beats: f64 },
    /// 始まる前に、取り消し・ほかの操作・停止で終わった。
    Withdrawn,
    /// 始められなかった ([`MAX_CELL_TAKES`] を超えた / 書き手のスレッドを作れない)。
    Refused,
}

/// 録音 1 つが終わった (始まらずに終わったときも、必ず 1 回届く)。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct CellTakeFinished {
    pub take_id: u64,
    pub end: CellTakeEnd,
    /// 印の全部 (途中経過で送った物も、確定した時刻で)。
    pub marks: Vec<CellTakeMark>,
}
